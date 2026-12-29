//! Standalone mode: the page of `memoryos ui` served by the local server itself, with nothing to sign
//! in to. Served only when `MEMORYOS_STANDALONE=true`. See specs/standalone.md.
//!
//! Whoever reaches this server may use the page, so configuration allows it on a loopback address
//! only. Two checks keep other websites out: `Host` must name this server, which stops DNS rebinding,
//! and `/api` needs the `X-MemoryOS-UI` header, which another site cannot send without a CORS
//! preflight, and nothing here approves one.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Extension, Request};
use axum::http::header;
use axum::middleware::{from_fn, Next};
use axum::response::Response;
use axum::routing::any;
use axum::Router;

use crate::app::{AppState, MAX_BODY_BYTES};
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::ui;
use crate::web::{pass_to_memory, require_page_header, MemoryRoutes};

/// The names a browser on this computer may call the server by.
#[derive(Clone)]
pub struct Standalone {
    hosts: Arc<[String; 2]>,
}

impl Standalone {
    pub fn new(address: SocketAddr) -> Self {
        let local = format!("localhost:{}", address.port());
        Self {
            hosts: Arc::new([address.to_string(), local]),
        }
    }
}

/// `served` holds every route of the API, without the API key check.
pub fn router(
    state: &AppState,
    standalone: Standalone,
    served: Router<AppState>,
) -> Router<AppState> {
    let memory = served
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state.clone());
    Router::new()
        .route("/api/{*target}", any(memory_request))
        .route_layer(from_fn(require_page_header))
        .merge(ui::assets(ui::standalone_index()))
        .route_layer(from_fn(require_own_host))
        .layer(Extension(standalone))
        .layer(Extension(MemoryRoutes(memory)))
}

async fn require_own_host(
    Extension(standalone): Extension<Standalone>,
    request: Request,
    next: Next,
) -> ApiResult<Response> {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok());
    if !host.is_some_and(|host| standalone.hosts.iter().any(|name| name == host)) {
        return Err(ApiError::forbidden("wrong Host header"));
    }
    Ok(next.run(request).await)
}

async fn memory_request(
    Extension(routes): Extension<MemoryRoutes>,
    request: Request,
) -> ApiResult<Response> {
    pass_to_memory(routes, Caller::standalone(), request).await
}
