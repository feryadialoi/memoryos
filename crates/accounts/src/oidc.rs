//! The provider side of sign-in: discovery, the authorization URL, the code exchange and the ID
//! token. The `openidconnect` crate checks signature, issuer, audience, expiry and nonce.

use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

use crate::{Error, Result};

const PROVIDER_TIMEOUT: Duration = Duration::from_secs(10);
/// Google publishes a new signing key well before it uses it.
const METADATA_TTL: Duration = Duration::from_secs(3600);

#[derive(Clone)]
pub struct OidcSettings {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_url: String,
}

pub(crate) struct Oidc {
    settings: OidcSettings,
    http: reqwest::Client,
    /// Fetched at the first sign-in, so the server starts while the provider is unreachable, and
    /// again after [`METADATA_TTL`], because it holds signing keys that the provider replaces.
    metadata: Mutex<Option<(Instant, CoreProviderMetadata)>>,
}

/// What the server keeps while the browser is at the provider.
pub(crate) struct Started {
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
    pub authorization_url: String,
}

/// The claims of a validated ID token.
pub(crate) struct Identity {
    pub subject: String,
    pub email: String,
    pub email_verified: bool,
    pub name: Option<String>,
}

fn failed(step: &'static str) -> impl Fn(String) -> Error {
    move |reason| Error::Provider(format!("{step}: {reason}"))
}

impl Oidc {
    pub fn new(settings: OidcSettings) -> Result<Self> {
        // Without redirects, as `openidconnect` asks: the provider must not send us elsewhere.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(PROVIDER_TIMEOUT)
            .build()
            .map_err(|e| failed("HTTP client")(e.to_string()))?;
        Ok(Self {
            settings,
            http,
            metadata: Mutex::new(None),
        })
    }

    async fn metadata(&self) -> Result<CoreProviderMetadata> {
        // Held while fetching, so many sign-ins at once fetch it once.
        let mut kept = self.metadata.lock().await;
        if let Some((fetched, metadata)) = kept.as_ref() {
            if fetched.elapsed() < METADATA_TTL {
                return Ok(metadata.clone());
            }
        }
        let issuer = IssuerUrl::new(self.settings.issuer.clone())
            .map_err(|e| failed("issuer")(e.to_string()))?;
        let metadata = CoreProviderMetadata::discover_async(issuer, &self.http)
            .await
            .map_err(|e| failed("discovery")(e.to_string()))?;
        *kept = Some((Instant::now(), metadata.clone()));
        Ok(metadata)
    }

    fn redirect_url(&self) -> Result<RedirectUrl> {
        RedirectUrl::new(self.settings.redirect_url.clone())
            .map_err(|e| failed("redirect URL")(e.to_string()))
    }

    pub async fn start(&self) -> Result<Started> {
        let client = CoreClient::from_provider_metadata(
            self.metadata().await?,
            ClientId::new(self.settings.client_id.clone()),
            Some(ClientSecret::new(self.settings.client_secret.clone())),
        )
        .set_redirect_uri(self.redirect_url()?);
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state, nonce) = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .add_scope(Scope::new("email".into()))
            .add_scope(Scope::new("profile".into()))
            // On a shared computer the last person's Google account must not be taken silently.
            .add_extra_param("prompt", "select_account")
            .set_pkce_challenge(challenge)
            .url();
        Ok(Started {
            state: state.secret().clone(),
            nonce: nonce.secret().clone(),
            pkce_verifier: verifier.secret().clone(),
            authorization_url: url.to_string(),
        })
    }

    pub async fn complete(&self, code: &str, verifier: &str, nonce: &str) -> Result<Identity> {
        let client = CoreClient::from_provider_metadata(
            self.metadata().await?,
            ClientId::new(self.settings.client_id.clone()),
            Some(ClientSecret::new(self.settings.client_secret.clone())),
        )
        .set_redirect_uri(self.redirect_url()?);
        let token = client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|e| failed("token endpoint")(e.to_string()))?
            .set_pkce_verifier(PkceCodeVerifier::new(verifier.to_owned()))
            .request_async(&self.http)
            .await
            .map_err(|e| failed("code exchange")(e.to_string()))?;
        let id_token = token
            .id_token()
            .ok_or_else(|| failed("code exchange")("no ID token".into()))?;
        let claims = id_token
            .claims(&client.id_token_verifier(), &Nonce::new(nonce.to_owned()))
            .map_err(|e| failed("ID token")(e.to_string()))?;
        Ok(Identity {
            subject: claims.subject().as_str().to_owned(),
            email: claims
                .email()
                .map(|email| email.as_str().to_owned())
                .ok_or_else(|| failed("ID token")("no email".into()))?,
            email_verified: claims.email_verified().unwrap_or(false),
            name: claims
                .name()
                .and_then(|names| names.get(None))
                .map(|name| name.as_str().to_owned()),
        })
    }
}
