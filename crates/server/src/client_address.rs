//! Which address a request comes from. Behind a proxy every connection comes from the proxy, which
//! names the client in a header. Anyone can send that header, so it counts only when the operator
//! names it and the connection comes from a private address, where the proxy is.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::Response;

use crate::app::AppState;

#[derive(Debug, Clone, Copy)]
pub struct ClientAddress(pub IpAddr);

pub async fn identify(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |peer| peer.0.ip());
    let address = client(peer, state.client_ip_header.as_deref(), request.headers());
    request.extensions_mut().insert(ClientAddress(address));
    next.run(request).await
}

fn client(peer: IpAddr, header: Option<&str>, headers: &HeaderMap) -> IpAddr {
    let named = header
        .filter(|_| is_private(peer))
        .and_then(|name| headers.get(name))
        .and_then(|value| value.to_str().ok()?.trim().parse().ok());
    named.unwrap_or(peer)
}

fn is_private(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: cloud-import.R-008
    #[test]
    fn the_header_counts_only_when_configured_and_sent_by_the_proxy() {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", "203.0.113.7".parse().expect("value"));
        let address =
            |peer: &str, header| client(peer.parse().expect("peer"), header, &headers).to_string();
        assert_eq!(address("172.18.0.1", Some("x-real-ip")), "203.0.113.7");
        assert_eq!(address("127.0.0.1", Some("x-real-ip")), "203.0.113.7");
        assert_eq!(address("127.0.0.1", None), "127.0.0.1");
        assert_eq!(address("198.51.100.9", Some("x-real-ip")), "198.51.100.9");
        headers.insert("x-real-ip", "203.0.113.7, 1.1.1.1".parse().expect("value"));
        assert_eq!(
            client(IpAddr::V4(Ipv4Addr::LOCALHOST), Some("x-real-ip"), &headers).to_string(),
            "127.0.0.1"
        );
    }
}
