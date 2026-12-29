//! MemoryOS in a browser for signed-in people: the page of `memoryos ui`, sign-in, the account and
//! `memoryos login`. Served only when accounts are configured. See specs/accounts.md.
//!
//! A session reads and reviews memory through the same handlers as an API key does: `/api` turns the
//! session into a [`Caller`] of the person's tenant and passes the request to the `/v1` routes.
//!
//! `/api` and `/account` need the `X-MemoryOS-UI` header, which another site cannot send without a
//! CORS preflight, and nothing here approves one. The approval form of `memoryos login` cannot carry
//! a header. It relies on the SameSite cookie, which a cross-site POST does not carry.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::middleware::{from_fn, from_fn_with_state, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, delete, get, post, put};
use axum::{Extension, Form, Json, Router};
use memoryos_accounts::token::is_secret_shaped;
use memoryos_accounts::{device_label, Accounts, Error, Role, SignedIn, SESSION_TTL};
use memoryos_core::{RequestContext, Scope};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tower::ServiceExt;
use uuid::Uuid;

use crate::app::{AppState, MAX_BODY_BYTES};
use crate::auth::{client_address, key_token, with_memberships, Caller};
use crate::error::{ApiError, ApiResult};
use crate::limits::Space;
use crate::rate_limit::AddressLimiter;
use crate::routes::{ApiJson, ApiPath, ApiQuery};
use crate::ui;

const SESSION_COOKIE: &str = "memoryos_session";
const SIGN_IN_COOKIE: &str = "memoryos_signin";
const SIGN_IN_SECONDS: u64 = 600;
const EXPORT_BUFFER_LINES: usize = 64;

#[derive(Clone)]
pub struct Web {
    pub accounts: Arc<Accounts>,
    /// The public URL is https, so cookies are Secure.
    pub secure: bool,
    /// Requests of people nobody knows yet, per client address.
    pub sign_ins: Arc<AddressLimiter>,
}

/// `served` holds every route of the API, without the API key check.
pub fn router(state: &AppState, web: Web, served: Router<AppState>) -> Router<AppState> {
    let memory = served
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state.clone());
    let signed_in = Router::new()
        .route("/api/{*target}", any(memory_request))
        .route("/account", get(account))
        .route("/account/sign-out", post(sign_out))
        .route("/account/sign-out-everywhere", post(sign_out_everywhere))
        .route("/account/sessions/{id}", delete(end_session))
        .route("/account/devices/{id}", delete(revoke_device))
        .route("/account/delete", post(delete_account))
        .route("/account/teams", post(create_team))
        .route("/account/space", get(space))
        .route("/account/teams/{slug}", get(team).delete(delete_team))
        .route(
            "/account/teams/{slug}/members/{user}",
            put(change_role).delete(remove_member),
        )
        .route("/account/teams/{slug}/invites", post(invite))
        .route(
            "/account/teams/{slug}/invites/{id}",
            delete(withdraw_invite),
        )
        .route("/account/invite/look", post(look_at_invite))
        .route("/account/invite/accept", post(accept_invite))
        .route_layer(from_fn(require_page_header));
    // A download is a plain link, which cannot send the header. It changes nothing.
    let signed_in = signed_in
        .route("/account/export", get(export))
        .route_layer(from_fn_with_state(state.clone(), require_session));
    Router::new()
        .route("/auth/google/login", get(start_sign_in))
        .route("/auth/google/callback", get(finish_sign_in))
        .route("/auth/cli/authorize", get(ask_device).post(approve_device))
        .route("/auth/cli/token", post(connect_device))
        .route_layer(from_fn(limit_sign_ins))
        .merge(signed_in)
        .merge(ui::assets(ui::cloud_index()))
        .layer(Extension(web))
        .layer(Extension(MemoryRoutes(memory)))
}

#[derive(Clone)]
pub(crate) struct MemoryRoutes(pub(crate) Router);

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound => Self::not_found(),
            Error::InvalidFlow => Self::signed_out("the login expired or was already used"),
            Error::NotAllowed(reason) => Self::forbidden(reason),
            Error::InvalidInput(reason) => Self::invalid_input(reason),
            other => {
                tracing::error!(error = %other, "an account operation failed");
                Self::internal()
            }
        }
    }
}

// ---- Cookies and checks -------------------------------------------------------------------------

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(found, value)| *found == name && !value.is_empty())
        .map(|(_, value)| value.to_owned())
}

/// Lax and not Strict, because the way back from Google starts on another site.
fn set_cookie(response: &mut Response, web: &Web, name: &str, value: &str, seconds: u64) {
    let secure = if web.secure { "; Secure" } else { "" };
    let text = format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={seconds}{secure}");
    if let Ok(value) = HeaderValue::from_str(&text) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

async fn session(web: &Web, headers: &HeaderMap) -> ApiResult<Option<SignedIn>> {
    let Some(token) = cookie(headers, SESSION_COOKIE) else {
        return Ok(None);
    };
    Ok(web.accounts.signed_in(&token).await?)
}

async fn require_session(
    State(state): State<AppState>,
    Extension(web): Extension<Web>,
    headers: HeaderMap,
    mut request: Request,
    next: Next,
) -> ApiResult<Response> {
    let signed_in = session(&web, &headers)
        .await?
        .ok_or_else(|| ApiError::signed_out("sign in first"))?;
    if let Some(limits) = &state.limits {
        limits.count_request(signed_in.user.id)?;
    }
    request.extensions_mut().insert(signed_in);
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn limit_sign_ins(
    Extension(web): Extension<Web>,
    request: Request,
    next: Next,
) -> ApiResult<Response> {
    web.sign_ins
        .take(client_address(&request))
        .map_err(|wait| ApiError::rate_limited(wait.as_secs_f64().ceil().max(1.0) as u64))?;
    Ok(next.run(request).await)
}

pub(crate) async fn require_page_header(request: Request, next: Next) -> ApiResult<Response> {
    if !request
        .headers()
        .contains_key(HeaderName::from_static(ui::TOKEN_HEADER))
    {
        return Err(ApiError::forbidden("this request must come from the page"));
    }
    Ok(next.run(request).await)
}

// ---- Memory -------------------------------------------------------------------------------------

async fn memory_request(
    State(state): State<AppState>,
    Extension(routes): Extension<MemoryRoutes>,
    Extension(signed_in): Extension<SignedIn>,
    request: Request,
) -> ApiResult<Response> {
    let caller = with_memberships(&state, Caller::signed_in(&signed_in)).await?;
    pass_to_memory(routes, caller, request).await
}

/// Answers a request of the page for `caller`, when it is one the page may make.
pub(crate) async fn pass_to_memory(
    MemoryRoutes(routes): MemoryRoutes,
    caller: Caller,
    request: Request,
) -> ApiResult<Response> {
    let (mut parts, body) = request.into_parts();
    let target = parts.uri.path().strip_prefix("/api/").unwrap_or_default();
    let path = ui::percent_decoded(target)
        .and_then(|target| ui::upstream_path(&parts.method, &target))
        .ok_or_else(ApiError::route_not_found)?;
    let uri = match parts.uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };
    parts.uri = uri
        .parse::<Uri>()
        .map_err(|_| ApiError::invalid_input("malformed address"))?;
    // The outer route's path parameters would otherwise be read as the inner route's.
    parts.extensions.clear();
    parts.extensions.insert(caller);
    match routes.oneshot(Request::from_parts(parts, body)).await {
        Ok(response) => Ok(response),
        Err(never) => match never {},
    }
}

// ---- Sign-in ------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct StartQuery {
    next: Option<String>,
}

async fn start_sign_in(
    Extension(web): Extension<Web>,
    ApiQuery(query): ApiQuery<StartQuery>,
) -> Response {
    let next = query.next.as_deref().unwrap_or("/");
    match web.accounts.start_sign_in(next).await {
        Ok(pending) => {
            let mut response = Redirect::to(&pending.authorization_url).into_response();
            set_cookie(
                &mut response,
                &web,
                SIGN_IN_COOKIE,
                &pending.reference,
                SIGN_IN_SECONDS,
            );
            response
        }
        Err(error) => sign_in_failed(&web, &error),
    }
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn finish_sign_in(
    Extension(web): Extension<Web>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<CallbackQuery>,
) -> Response {
    if let Some(reason) = query.error {
        return sign_in_failed(&web, &Error::Provider(reason));
    }
    let reference = cookie(&headers, SIGN_IN_COOKIE);
    let (Some(reference), Some(state), Some(code)) = (reference, query.state, query.code) else {
        return sign_in_failed(&web, &Error::InvalidFlow);
    };
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok());
    match web
        .accounts
        .complete_sign_in(&reference, &state, &code, agent)
        .await
    {
        Ok(done) => {
            let mut response = Redirect::to(&done.return_to).into_response();
            let seconds = SESSION_TTL.as_secs();
            set_cookie(
                &mut response,
                &web,
                SESSION_COOKIE,
                &done.session_token,
                seconds,
            );
            set_cookie(&mut response, &web, SIGN_IN_COOKIE, "", 0);
            response
        }
        Err(error) => sign_in_failed(&web, &error),
    }
}

/// The page turns the word after `signin=` into a sentence.
fn sign_in_failed(web: &Web, error: &Error) -> Response {
    let reason = match error {
        Error::SignupClosed => "closed",
        Error::SignupFull => "full",
        Error::EmailNotVerified => "unverified",
        Error::InvalidFlow => "expired",
        _ => "failed",
    };
    tracing::warn!(%error, "sign-in failed");
    let mut response = Redirect::to(&format!("/?signin={reason}")).into_response();
    set_cookie(&mut response, web, SIGN_IN_COOKIE, "", 0);
    response
}

// ---- The account --------------------------------------------------------------------------------

async fn account(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(json!({
        "user": me.user,
        "session_id": me.session_id,
        "sessions": web.accounts.sessions(me.user.id).await?,
        "devices": web.accounts.devices(me.user.id).await?,
        "teams": web.accounts.memberships(me.user.id).await?,
    })))
}

#[derive(Deserialize)]
struct SpaceQuery {
    team: Option<String>,
}

/// How much of the person's own memory is used, or of a team they are in.
async fn space(
    State(state): State<AppState>,
    Extension(me): Extension<SignedIn>,
    ApiQuery(query): ApiQuery<SpaceQuery>,
) -> ApiResult<Json<Option<Space>>> {
    let caller = with_memberships(&state, Caller::signed_in(&me)).await?;
    let memory = match query.team {
        None => &caller,
        Some(slug) => caller.within(&Scope::shared(format!("team.{slug}")))?,
    };
    let Some(limits) = &state.limits else {
        return Ok(Json(None));
    };
    let space = limits.space(&state.services.store, &memory.ctx).await?;
    Ok(Json(space))
}

fn signed_out_response(web: &Web) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    set_cookie(&mut response, web, SESSION_COOKIE, "", 0);
    response
}

async fn sign_out(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
) -> ApiResult<Response> {
    web.accounts.end_session(me.user.id, me.session_id).await?;
    Ok(signed_out_response(&web))
}

async fn sign_out_everywhere(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
) -> ApiResult<Response> {
    web.accounts.sign_out_everywhere(me.user.id).await?;
    Ok(signed_out_response(&web))
}

async fn end_session(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    web.accounts.end_session(me.user.id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke_device(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    web.accounts.revoke_device(me.user.id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct DeleteAccount {
    /// Typed by the person, so a stray click cannot delete an account.
    email: String,
}

async fn delete_account(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiJson(body): ApiJson<DeleteAccount>,
) -> ApiResult<Response> {
    if !body.email.trim().eq_ignore_ascii_case(&me.user.email) {
        return Err(ApiError::invalid_input(
            "the email does not match this account",
        ));
    }
    web.accounts.delete_user(me.user.id).await?;
    tracing::info!(user = %me.user.id, "account deleted");
    Ok(signed_out_response(&web))
}

// ---- Teams (specs/teams.md) ---------------------------------------------------------------------

#[derive(Deserialize)]
struct NewTeam {
    name: String,
    slug: String,
}

async fn create_team(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiJson(body): ApiJson<NewTeam>,
) -> ApiResult<impl IntoResponse> {
    let created = web.accounts.create_team(me.user.id, &body.name, &body.slug);
    Ok((StatusCode::CREATED, Json(created.await?)))
}

async fn team(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiPath(slug): ApiPath<String>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(web.accounts.team(me.user.id, &slug).await?))
}

async fn delete_team(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiPath(slug): ApiPath<String>,
) -> ApiResult<StatusCode> {
    web.accounts.delete_team(me.user.id, &slug).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RoleBody {
    role: Role,
}

async fn change_role(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiPath((slug, user)): ApiPath<(String, Uuid)>,
    ApiJson(body): ApiJson<RoleBody>,
) -> ApiResult<StatusCode> {
    web.accounts
        .change_role(me.user.id, &slug, user, body.role)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_member(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiPath((slug, user)): ApiPath<(String, Uuid)>,
) -> ApiResult<StatusCode> {
    web.accounts.remove_member(me.user.id, &slug, user).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn invite(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiPath(slug): ApiPath<String>,
    ApiJson(body): ApiJson<RoleBody>,
) -> ApiResult<impl IntoResponse> {
    let (invite, expires_at) = web.accounts.invite(me.user.id, &slug, body.role).await?;
    let body = json!({"invite": invite, "expires_at": expires_at});
    Ok((StatusCode::CREATED, Json(body)))
}

async fn withdraw_invite(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiPath((slug, id)): ApiPath<(String, Uuid)>,
) -> ApiResult<StatusCode> {
    web.accounts.withdraw_invite(me.user.id, &slug, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// In a body and not an address, so an invite never reaches a log.
#[derive(Deserialize)]
struct InviteBody {
    invite: String,
}

async fn look_at_invite(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiJson(body): ApiJson<InviteBody>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(
        web.accounts
            .look_at_invite(me.user.id, &body.invite)
            .await?,
    ))
}

async fn accept_invite(
    Extension(web): Extension<Web>,
    Extension(me): Extension<SignedIn>,
    ApiJson(body): ApiJson<InviteBody>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(
        web.accounts.accept_invite(me.user.id, &body.invite).await?,
    ))
}

async fn export(
    State(state): State<AppState>,
    Extension(me): Extension<SignedIn>,
) -> ApiResult<Response> {
    let ctx = RequestContext {
        tenant: me.user.tenant(),
        actor: Caller::signed_in(&me).ctx.actor,
    };
    let (sender, receiver) = mpsc::channel::<String>(EXPORT_BUFFER_LINES);
    let store = state.services.store.clone();
    let export = tokio::spawn(async move { store.export_tenant(&ctx, sender).await });
    let lines = futures_util::stream::unfold(
        (receiver, Some(export)),
        |(mut receiver, mut export)| async move {
            if let Some(line) = receiver.recv().await {
                return Some((Ok(line + "\n"), (receiver, export)));
            }
            // An error here breaks the download off, so the browser does not call it complete.
            match export.take()?.await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => {
                    tracing::error!(%error, "an export failed");
                    Some((
                        Err(std::io::Error::other("export failed")),
                        (receiver, None),
                    ))
                }
                Err(_) => Some((
                    Err(std::io::Error::other("export stopped")),
                    (receiver, None),
                )),
            }
        },
    );
    let headers = [
        (header::CONTENT_TYPE, "application/x-ndjson"),
        (
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"memoryos-export.ndjson\"",
        ),
    ];
    Ok((headers, Body::from_stream(lines)).into_response())
}

// ---- `memoryos login` ---------------------------------------------------------------------------

/// What `memoryos login` puts on the address it opens, and the form sends back.
#[derive(Deserialize)]
struct DeviceRequest {
    port: u16,
    code_challenge: String,
    state: String,
    device: String,
}

impl DeviceRequest {
    /// Both values are url-safe text, so they can stand in HTML and in an address as they are.
    fn is_valid(&self) -> bool {
        self.port >= 1024 && is_secret_shaped(&self.code_challenge) && is_secret_shaped(&self.state)
    }
}

async fn ask_device(
    Extension(web): Extension<Web>,
    headers: HeaderMap,
    uri: Uri,
    ApiQuery(request): ApiQuery<DeviceRequest>,
) -> ApiResult<Response> {
    if !request.is_valid() {
        return Ok(invalid_device_request());
    }
    let Some(me) = session(&web, &headers).await? else {
        let back = uri.path_and_query().map_or("/", |target| target.as_str());
        let mut login = String::from("/auth/google/login?next=");
        login.push_str(&ui::percent_encoded(back));
        return Ok(Redirect::to(&login).into_response());
    };
    let device = escape(&device_label(&request.device));
    let body = format!(
        "<h1>Connect this computer?</h1>\
         <p><strong>{device}</strong> asks to use your memory as <strong>{email}</strong>.</p>\
         <p>Agents on it will read and save your memory. You can disconnect it on your account page.</p>\
         <p class=\"help\">Only connect if you just ran <code>memoryos login</code>.</p>\
         <form method=\"post\" action=\"/auth/cli/authorize\">\
         <input type=\"hidden\" name=\"port\" value=\"{port}\">\
         <input type=\"hidden\" name=\"code_challenge\" value=\"{challenge}\">\
         <input type=\"hidden\" name=\"state\" value=\"{state}\">\
         <input type=\"hidden\" name=\"device\" value=\"{device}\">\
         <a class=\"ds-btn\" href=\"/\">Cancel</a> \
         <button class=\"ds-btn ds-btn-primary\" type=\"submit\">Connect</button></form>",
        email = escape(&me.user.email),
        port = request.port,
        challenge = request.code_challenge,
        state = request.state,
    );
    Ok(card(StatusCode::OK, "Connect this computer", &body))
}

async fn approve_device(
    Extension(web): Extension<Web>,
    headers: HeaderMap,
    Form(request): Form<DeviceRequest>,
) -> ApiResult<Response> {
    if !request.is_valid() {
        return Ok(invalid_device_request());
    }
    let me = session(&web, &headers)
        .await?
        .ok_or_else(|| ApiError::signed_out("sign in first"))?;
    let code = web
        .accounts
        .approve_device(me.user.id, &request.device, &request.code_challenge)
        .await?;
    // The host is fixed, so a forged request can only send the code to this computer.
    let back = format!(
        "http://127.0.0.1:{}/callback?code={code}&state={}",
        request.port, request.state
    );
    Ok(Redirect::to(&back).into_response())
}

fn invalid_device_request() -> Response {
    card(
        StatusCode::BAD_REQUEST,
        "Not a valid login",
        "<h1>This link does not work</h1><p>Run <code>memoryos login</code> again.</p>",
    )
}

#[derive(Deserialize)]
struct DeviceToken {
    code: String,
    code_verifier: String,
}

async fn connect_device(
    Extension(web): Extension<Web>,
    ApiJson(body): ApiJson<DeviceToken>,
) -> ApiResult<impl IntoResponse> {
    let keys = web
        .accounts
        .connect_device(&body.code, &body.code_verifier, key_token)
        .await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(keys)))
}

/// `DELETE /v1/device`: `memoryos logout`, with either key of the device.
pub async fn disconnect_device(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
) -> ApiResult<StatusCode> {
    let web = state.accounts.ok_or_else(ApiError::not_found)?;
    web.accounts.revoke_device_of_key(caller.key.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn card(status: StatusCode, title: &str, body: &str) -> Response {
    let page = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"light dark\"><title>{title} · MemoryOS</title>\
         <link rel=\"stylesheet\" href=\"/style.css\"><link rel=\"stylesheet\" href=\"/ds.css\"></head>\
         <body class=\"ds-body\"><main class=\"sign-in\"><div class=\"ds-panel sign-in-card\">{body}</div></main></body></html>"
    );
    // The browser checks form-action again on the redirect that follows the form.
    let policy = "default-src 'none'; style-src 'self'; base-uri 'none'; \
                  form-action 'self' http://127.0.0.1:*; frame-ancestors 'none'";
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    (status, headers, page).into_response()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
