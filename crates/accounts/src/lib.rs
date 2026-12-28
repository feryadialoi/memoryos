//! People, sign-in, browser sessions and devices, in Postgres only. See specs/accounts.md and
//! docs/adr/0010-accounts.md.

mod oidc;
mod teams;
pub mod token;

use std::time::Duration;

use chrono::{DateTime, Utc};
use memoryos_core::Trust;
use serde::Serialize;
use sqlx::postgres::PgPoolOptions;
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

pub use oidc::OidcSettings;
pub use teams::{
    is_team_scope, is_team_tenant, Invite, InviteLook, Membership, Role, Team, TeamMember, TeamPage,
};

const MAX_CONNECTIONS: u32 = 5;
const SIGN_IN_TTL: Duration = Duration::from_secs(600);
const CLI_CODE_TTL: Duration = Duration::from_secs(120);
pub const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
/// Every scope of a person's own tenant.
const ALL_SCOPES: [&str; 3] = ["agent:*", "user:*", "shared:*"];
const MAX_NAME_CHARS: usize = 100;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Also for a used, expired or forged reference: the caller learns nothing more.
    #[error("the sign-in expired or was already used")]
    InvalidFlow,
    #[error("the sign-in provider refused: {0}")]
    Provider(String),
    #[error("the Google account has no verified email")]
    EmailNotVerified,
    #[error("sign-up is closed")]
    SignupClosed,
    #[error("all new accounts of today are taken")]
    SignupFull,
    #[error("not found")]
    NotFound,
    /// The person may not do this in the team. The text is shown to them.
    #[error("{0}")]
    NotAllowed(&'static str),
    /// The text is shown to the person.
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    Internal(String),
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Who may create an account.
#[derive(Debug, Clone)]
pub struct Signup {
    /// Always, in lowercase.
    pub emails: Vec<String>,
    /// Anyone else, up to this many in 24 hours. `None` while sign-up is closed.
    pub open_per_day: Option<i64>,
}

impl Signup {
    /// Called in the transaction that creates the account.
    async fn admit(&self, tx: &mut PgConnection, email: &str) -> Result<()> {
        if self.emails.contains(&email.to_lowercase()) {
            return Ok(());
        }
        let per_day = self.open_per_day.ok_or(Error::SignupClosed)?;
        // One at a time, so several cannot take the last place.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('memoryos signup', 0))")
            .execute(&mut *tx)
            .await?;
        let today: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM users WHERE created_at > now() - interval '24 hours'",
        )
        .fetch_one(&mut *tx)
        .await?;
        if today >= per_day {
            return Err(Error::SignupFull);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct User {
    pub id: Uuid,
    pub email: String,
    pub display_name: String,
    pub created_at: DateTime<Utc>,
}

impl User {
    pub fn tenant(&self) -> String {
        personal_tenant(self.id)
    }
}

const PERSONAL_TENANT_PREFIX: &str = "u_";

pub fn personal_tenant(user: Uuid) -> String {
    format!("{PERSONAL_TENANT_PREFIX}{}", user.simple())
}

pub fn is_personal_tenant(tenant: &str) -> bool {
    personal_user(tenant).is_some()
}

/// The person a personal tenant belongs to.
pub fn personal_user(tenant: &str) -> Option<Uuid> {
    let id = tenant.strip_prefix(PERSONAL_TENANT_PREFIX)?;
    Uuid::try_parse(id).ok()
}

/// The person behind a request, and the session it came with.
#[derive(Debug, Clone)]
pub struct SignedIn {
    pub session_id: Uuid,
    pub user: User,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Session {
    pub id: Uuid,
    pub user_agent: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Device {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

pub struct PendingSignIn {
    /// For the browser's cookie.
    pub reference: String,
    pub authorization_url: String,
}

pub struct CompletedSignIn {
    pub session_token: String,
    pub return_to: String,
}

/// The two keys of a device, shown once.
#[derive(Debug, Serialize)]
pub struct DeviceKeys {
    pub agent_key: String,
    pub admin_key: String,
    pub email: String,
}

pub struct Accounts {
    pool: PgPool,
    oidc: oidc::Oidc,
    signup: Signup,
}

impl Accounts {
    pub async fn connect(database_url: &str, oidc: OidcSettings, signup: Signup) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .acquire_timeout(Duration::from_secs(10))
            .connect(database_url)
            .await?;
        Ok(Self {
            pool,
            oidc: oidc::Oidc::new(oidc)?,
            signup,
        })
    }

    // ---- Sign-in ------------------------------------------------------------------------------

    /// `return_to` is a path on this server, checked by [`is_local_path`].
    pub async fn start_sign_in(&self, return_to: &str) -> Result<PendingSignIn> {
        let return_to = if is_local_path(return_to) {
            return_to
        } else {
            "/"
        };
        let started = self.oidc.start().await?;
        let reference = secret()?;
        sqlx::query("DELETE FROM oauth_states WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        sqlx::query(
            "INSERT INTO oauth_states \
             (reference_hash, state, pkce_verifier, nonce, return_to, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(token::hash(&reference))
        .bind(&started.state)
        .bind(&started.pkce_verifier)
        .bind(&started.nonce)
        .bind(return_to)
        .bind(Utc::now() + SIGN_IN_TTL)
        .execute(&self.pool)
        .await?;
        Ok(PendingSignIn {
            reference,
            authorization_url: started.authorization_url,
        })
    }

    /// The reference is spent whatever happens after, so a failed attempt cannot be repeated.
    pub async fn complete_sign_in(
        &self,
        reference: &str,
        state: &str,
        code: &str,
        user_agent: Option<&str>,
    ) -> Result<CompletedSignIn> {
        let pending: Option<(String, String, String, String)> = sqlx::query_as(
            "DELETE FROM oauth_states WHERE reference_hash = $1 AND expires_at > now() \
             RETURNING state, pkce_verifier, nonce, return_to",
        )
        .bind(token::hash(reference))
        .fetch_optional(&self.pool)
        .await?;
        let (expected, verifier, nonce, return_to) = pending.ok_or(Error::InvalidFlow)?;
        // Hashes, so the comparison takes the same time wherever the texts differ.
        if token::hash(state) != token::hash(&expected) {
            return Err(Error::InvalidFlow);
        }
        let identity = self.oidc.complete(code, &verifier, &nonce).await?;
        if !identity.email_verified {
            return Err(Error::EmailNotVerified);
        }
        let mut tx = self.pool.begin().await?;
        let user = self.find_or_create(&mut tx, &identity).await?;
        let session_token = secret()?;
        sqlx::query("DELETE FROM browser_sessions WHERE user_id = $1 AND expires_at <= now()")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO browser_sessions (id, user_id, token_hash, user_agent, expires_at) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(user)
        .bind(token::hash(&session_token))
        .bind(user_agent.map(|text| clip(text, 300)))
        .bind(Utc::now() + SESSION_TTL)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(CompletedSignIn {
            session_token,
            return_to,
        })
    }

    async fn find_or_create(
        &self,
        tx: &mut PgConnection,
        identity: &oidc::Identity,
    ) -> Result<Uuid> {
        // Two first sign-ins of one person at once would otherwise create two users.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('google:' || $1, 0))")
            .bind(&identity.subject)
            .execute(&mut *tx)
            .await?;
        let name = identity
            .name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&identity.email);
        let name = clip(name, MAX_NAME_CHARS);
        let known: Option<Uuid> = sqlx::query_scalar(
            "UPDATE users SET email = $2, display_name = $3 \
             WHERE id = (SELECT user_id FROM external_identities \
                         WHERE provider = 'google' AND subject = $1) \
             RETURNING id",
        )
        .bind(&identity.subject)
        .bind(&identity.email)
        .bind(&name)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(id) = known {
            return Ok(id);
        }
        self.signup.admit(tx, &identity.email).await?;
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(&identity.email)
            .bind(&name)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO external_identities (provider, subject, user_id) VALUES ('google', $1, $2)",
        )
        .bind(&identity.subject)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        Ok(id)
    }

    // ---- Sessions -----------------------------------------------------------------------------

    /// Records the use at most every 5 minutes, so reading a page is not a stream of writes.
    pub async fn signed_in(&self, session_token: &str) -> Result<Option<SignedIn>> {
        #[derive(FromRow)]
        struct Found {
            session_id: Uuid,
            stale: bool,
            #[sqlx(flatten)]
            user: User,
        }
        let found: Option<Found> = sqlx::query_as(
            "SELECT s.id AS session_id, s.last_used_at < now() - interval '5 minutes' AS stale, \
                    u.id, u.email, u.display_name, u.created_at \
             FROM browser_sessions s JOIN users u ON u.id = s.user_id \
             WHERE s.token_hash = $1 AND s.expires_at > now()",
        )
        .bind(token::hash(session_token))
        .fetch_optional(&self.pool)
        .await?;
        let Some(found) = found else {
            return Ok(None);
        };
        if found.stale {
            sqlx::query("UPDATE browser_sessions SET last_used_at = now() WHERE id = $1")
                .bind(found.session_id)
                .execute(&self.pool)
                .await?;
        }
        Ok(Some(SignedIn {
            session_id: found.session_id,
            user: found.user,
        }))
    }

    pub async fn sessions(&self, user: Uuid) -> Result<Vec<Session>> {
        Ok(sqlx::query_as(
            "SELECT id, user_agent, created_at, last_used_at FROM browser_sessions \
             WHERE user_id = $1 AND expires_at > now() ORDER BY last_used_at DESC, id",
        )
        .bind(user)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn end_session(&self, user: Uuid, session: Uuid) -> Result<()> {
        let ended = sqlx::query("DELETE FROM browser_sessions WHERE id = $1 AND user_id = $2")
            .bind(session)
            .bind(user)
            .execute(&self.pool)
            .await?;
        one_changed(ended.rows_affected())
    }

    /// Ends every session and revokes every device.
    pub async fn sign_out_everywhere(&self, user: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM browser_sessions WHERE user_id = $1")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM cli_login_codes WHERE user_id = $1")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE api_keys SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL",
        )
        .bind(user)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    // ---- Devices ------------------------------------------------------------------------------

    pub async fn devices(&self, user: Uuid) -> Result<Vec<Device>> {
        Ok(sqlx::query_as(
            "SELECT device_id AS id, min(name) AS name, min(created_at) AS created_at, \
                    max(last_used_at) AS last_used_at \
             FROM api_keys WHERE user_id = $1 AND device_id IS NOT NULL AND revoked_at IS NULL \
             GROUP BY device_id ORDER BY max(last_used_at) DESC NULLS LAST, device_id",
        )
        .bind(user)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn revoke_device(&self, user: Uuid, device: Uuid) -> Result<()> {
        let revoked = sqlx::query(
            "UPDATE api_keys SET revoked_at = now() \
             WHERE user_id = $1 AND device_id = $2 AND revoked_at IS NULL",
        )
        .bind(user)
        .bind(device)
        .execute(&self.pool)
        .await?;
        one_changed(revoked.rows_affected())
    }

    /// For `memoryos logout`: the device that `key` belongs to.
    pub async fn revoke_device_of_key(&self, key: Uuid) -> Result<()> {
        let revoked = sqlx::query(
            "UPDATE api_keys SET revoked_at = now() WHERE revoked_at IS NULL AND device_id = \
             (SELECT device_id FROM api_keys WHERE id = $1)",
        )
        .bind(key)
        .execute(&self.pool)
        .await?;
        one_changed(revoked.rows_affected())
    }

    /// The person approved `memoryos login` in the browser. The code goes back to that program.
    pub async fn approve_device(
        &self,
        user: Uuid,
        device_name: &str,
        code_challenge: &str,
    ) -> Result<String> {
        let code = secret()?;
        sqlx::query("DELETE FROM cli_login_codes WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        sqlx::query(
            "INSERT INTO cli_login_codes \
             (code_hash, user_id, device_name, code_challenge, expires_at) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(token::hash(&code))
        .bind(user)
        .bind(device_label(device_name))
        .bind(code_challenge)
        .bind(Utc::now() + CLI_CODE_TTL)
        .execute(&self.pool)
        .await?;
        Ok(code)
    }

    /// `make_key` turns a secret into a key's token. A wrong verifier also spends the code.
    pub async fn connect_device(
        &self,
        code: &str,
        verifier: &str,
        make_key: impl Fn(String) -> String,
    ) -> Result<DeviceKeys> {
        let taken: Option<(Uuid, String, String)> = sqlx::query_as(
            "DELETE FROM cli_login_codes WHERE code_hash = $1 AND expires_at > now() \
             RETURNING user_id, device_name, code_challenge",
        )
        .bind(token::hash(code))
        .fetch_optional(&self.pool)
        .await?;
        let (user, name, challenge) = taken.ok_or(Error::InvalidFlow)?;
        if token::pkce_challenge(verifier) != challenge {
            return Err(Error::InvalidFlow);
        }
        let mut tx = self.pool.begin().await?;
        let email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
        let device = Uuid::now_v7();
        let agent_key = make_key(secret()?);
        let admin_key = make_key(secret()?);
        for (key, trust, admin) in [
            (&agent_key, Trust::Agent, false),
            (&admin_key, Trust::System, true),
        ] {
            sqlx::query(
                "INSERT INTO api_keys \
                 (id, tenant, name, key_hash, scopes, max_trust, is_admin, user_id, device_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(Uuid::now_v7())
            .bind(personal_tenant(user))
            .bind(&name)
            .bind(token::hash(key))
            .bind(all_scopes())
            .bind(trust.as_str())
            .bind(admin)
            .bind(user)
            .bind(device)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(DeviceKeys {
            agent_key,
            admin_key,
            email,
        })
    }

    // ---- The end of an account ----------------------------------------------------------------

    /// Sessions, keys, identities, memberships and invites go with the user row, by their foreign keys.
    /// Refused while a team would be left without an owner.
    pub async fn delete_user(&self, user: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        teams::leave_all(&mut tx, user).await?;
        memoryos_store::delete_tenant(&mut tx, &personal_tenant(user))
            .await
            .map_err(|e| Error::Internal(e.to_string()))?;
        let deleted = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        one_changed(deleted.rows_affected())?;
        tx.commit().await?;
        Ok(())
    }
}

/// The scope patterns of a person's own keys and session.
pub fn all_scopes() -> Vec<String> {
    ALL_SCOPES.map(str::to_owned).to_vec()
}

fn secret() -> Result<String> {
    token::random_secret().map_err(Error::Internal)
}

fn one_changed(rows: u64) -> Result<()> {
    if rows == 0 {
        Err(Error::NotFound)
    } else {
        Ok(())
    }
}

fn clip(text: &str, chars: usize) -> String {
    text.trim().chars().take(chars).collect()
}

/// A device's name comes from the program that asks, so control characters are dropped.
pub fn device_label(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).collect();
    let label = clip(&clean, MAX_NAME_CHARS);
    if label.is_empty() {
        "Unnamed device".to_owned()
    } else {
        label
    }
}

/// A path the browser resolves on this server. A second `/` or a `\` would name another host.
fn is_local_path(path: &str) -> bool {
    path.starts_with('/')
        && !path[1..].starts_with(['/', '\\'])
        && !path.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_on_this_server_are_returned_to() {
        for good in ["/", "/auth/cli/authorize?port=1"] {
            assert!(is_local_path(good), "{good}");
        }
        for bad in ["", "https://a.b", "//a.b", "/\\a.b", "/a\nb", "a"] {
            assert!(!is_local_path(bad), "{bad}");
        }
    }

    #[test]
    fn device_names_are_cleaned_and_never_empty() {
        assert_eq!(device_label(" Mac\u{1b}[2J "), "Mac[2J");
        assert_eq!(device_label("\n"), "Unnamed device");
        assert_eq!(
            device_label(&"x".repeat(500)).chars().count(),
            MAX_NAME_CHARS
        );
    }
}
