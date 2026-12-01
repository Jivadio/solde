// SPDX-License-Identifier: AGPL-3.0-or-later
//! Streamable HTTP transport, mounted in Axum behind a bearer and `Origin`
//! guard.
//!
//! Order matters: the guard runs before the MCP service sees the request, so an
//! unauthenticated caller never reaches the protocol handler.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, ORIGIN, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

use crate::config::{AllowedOrigin, BearerToken, HttpConfig, OriginHeader};
use crate::tools::SpikeTools;

/// The only path of the MCP endpoint. Streamable HTTP uses one URL, so nothing
/// else is routed.
pub const MCP_PATH: &str = "/mcp";

/// Everything the guard needs, cloned per request.
#[derive(Clone)]
struct HttpPolicy {
    bearer: Arc<BearerToken>,
    allowed_origins: Arc<[AllowedOrigin]>,
}

impl HttpPolicy {
    fn new(bearer: BearerToken, allowed_origins: Vec<AllowedOrigin>) -> Self {
        Self {
            bearer: Arc::new(bearer),
            allowed_origins: allowed_origins.into(),
        }
    }

    /// A browser sends `Origin`; a CLI or a desktop client does not. A missing
    /// header is accepted (the bearer token still has to match), a present one
    /// must be on the allowlist.
    ///
    /// Exactly one header is allowed: `HeaderMap::get` returns the first value,
    /// so a doubled header would otherwise let a second, unvetted origin travel
    /// to the transport.
    fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        let mut values = headers.get_all(ORIGIN).iter();
        let Some(value) = values.next() else {
            return true;
        };
        if values.next().is_some() {
            tracing::warn!("rejected a request with more than one Origin header");
            return false;
        }
        let origin = value
            .to_str()
            .ok()
            .and_then(OriginHeader::parse)
            .filter(|origin| {
                self.allowed_origins
                    .iter()
                    .any(|allowed| allowed.permits(origin))
            });
        if origin.is_none() {
            tracing::warn!(
                origin = %value.to_str().unwrap_or("<non-ASCII>"),
                "rejected an Origin that is not on the allowlist"
            );
        }
        origin.is_some()
    }

    /// `Authorization: Bearer <token>`, compared in constant time. Runs before
    /// the `Origin` check so an unauthenticated caller cannot learn which
    /// origins the allowlist contains from 401-versus-403.
    fn bearer_allowed(&self, headers: &HeaderMap) -> bool {
        let mut values = headers.get_all(AUTHORIZATION).iter();
        let Some(value) = values.next() else {
            tracing::warn!("rejected a request without Authorization");
            return false;
        };
        if values.next().is_some() {
            tracing::warn!("rejected a request with more than one Authorization header");
            return false;
        }
        let Some(value) = value.to_str().ok() else {
            tracing::warn!("rejected a non-ASCII Authorization header");
            return false;
        };
        let Some((scheme, token)) = value.split_once(' ') else {
            tracing::warn!("rejected a malformed Authorization header");
            return false;
        };
        if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
            tracing::warn!(
                scheme,
                "rejected an Authorization header that is not a bearer token"
            );
            return false;
        }
        if self.bearer.matches(token.as_bytes()) {
            true
        } else {
            tracing::warn!("rejected a request with a wrong bearer token");
            false
        }
    }
}

/// Host header values the transport accepts.
///
/// `rmcp` defaults to loopback hosts, but `SPIKE_MCP_BIND` accepts any loopback
/// address, so the list has to follow the bind: otherwise `127.0.0.2` passes
/// configuration and is then refused by the transport with a plain-text 403.
fn allowed_hosts(bind: SocketAddr) -> Vec<String> {
    let host = match bind.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    vec!["localhost".to_owned(), host]
}

/// The HTTP application: one guarded MCP endpoint, JSON errors elsewhere.
pub fn router(config: HttpConfig) -> Router {
    let hosts = allowed_hosts(config.bind);
    let policy = HttpPolicy::new(config.bearer, config.allowed_origins);

    // `rmcp` validates `Host` against this list (DNS rebinding). Its own origin
    // check is switched off because `guard` is the single policy: the guard runs
    // first and answers with a typed error.
    let mcp_config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(hosts)
        .disable_allowed_origins();

    let mcp = Router::new()
        .route_service(
            MCP_PATH,
            StreamableHttpService::new(
                || Ok(SpikeTools::new()),
                LocalSessionManager::default().into(),
                mcp_config,
            ),
        )
        .layer(middleware::from_fn_with_state(policy, guard));

    Router::new().merge(mcp).fallback(not_found)
}

/// Rejects a request whose bearer token or `Origin` is not acceptable.
///
/// Authentication comes first: an unauthenticated caller must not be able to
/// probe the `Origin` allowlist through the status code.
async fn guard(State(policy): State<HttpPolicy>, request: Request, next: Next) -> Response {
    if !policy.bearer_allowed(request.headers()) {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "a valid bearer token is required",
        );
    }
    if !policy.origin_allowed(request.headers()) {
        return error_response(
            StatusCode::FORBIDDEN,
            "forbidden_origin",
            "this Origin is not allowed",
        );
    }
    next.run(request).await
}

async fn not_found() -> impl IntoResponse {
    error_response(
        StatusCode::NOT_FOUND,
        "not_found",
        "the only endpoint is /mcp",
    )
}

#[derive(Debug, serde::Serialize)]
struct ErrorBody {
    code: &'static str,
    message: &'static str,
}

fn error_response(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    let mut response = (status, axum::Json(ErrorBody { code, message })).into_response();
    if status == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}

/// Serves the endpoint until ctrl-c.
pub async fn serve(config: HttpConfig) -> anyhow::Result<()> {
    let bind = config.bind;
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|error| anyhow::anyhow!("cannot bind {bind}: {error}"))?;
    tracing::info!(
        %bind,
        path = MCP_PATH,
        "MCP Streamable HTTP endpoint listening"
    );
    axum::serve(listener, router(config))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| anyhow::anyhow!("HTTP server error: {error}"))?;
    Ok(())
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::warn!(%error, "cannot listen for ctrl-c");
        std::future::pending::<()>().await;
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AllowedOrigin, BearerToken, EXAMPLE_TOKEN, HttpConfig};
    use axum::body::Body;
    use axum::http::header::{CONTENT_TYPE, HOST};
    use axum::http::{HeaderMap, Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt as _;

    fn config() -> HttpConfig {
        HttpConfig {
            bind: "127.0.0.1:0".parse().expect("a valid bind address"),
            bearer: BearerToken::new(EXAMPLE_TOKEN).expect("a valid token"),
            allowed_origins: vec![
                AllowedOrigin::parse("http://localhost:5173").expect("a valid origin"),
            ],
        }
    }

    fn post() -> axum::http::request::Builder {
        Request::post(MCP_PATH)
            .header(CONTENT_TYPE, "application/json")
            .header("accept", "application/json, text/event-stream")
    }

    async fn send(request: Request<Body>) -> (StatusCode, HeaderMap, serde_json::Value) {
        send_with(config(), request).await
    }

    async fn send_with(
        config: HttpConfig,
        request: Request<Body>,
    ) -> (StatusCode, HeaderMap, serde_json::Value) {
        let (status, headers, bytes) = send_raw(config, request).await;
        let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, headers, body)
    }

    /// Like `send`, but keeps the body as text: the transport answers some
    /// refusals (a bad `Host`) in plain text, not JSON.
    async fn send_text(config: HttpConfig, request: Request<Body>) -> (StatusCode, String) {
        let (status, _, bytes) = send_raw(config, request).await;
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn send_raw(
        config: HttpConfig,
        request: Request<Body>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let response = router(config)
            .oneshot(request)
            .await
            .expect("the router answers");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("the body is readable")
            .to_bytes()
            .to_vec();
        (status, headers, bytes)
    }

    /// Asserts the guard let the request through: no guard status, no server
    /// error, and not our own `ErrorBody` shape. A looser check would also pass
    /// on a 500 and hide a broken middleware.
    fn assert_reached_the_protocol(status: StatusCode, body: &serde_json::Value) {
        assert_ne!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert_ne!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(!status.is_server_error(), "{status}: {body}");
        assert!(body.get("code").is_none(), "guard error shape: {body}");
    }

    #[tokio::test]
    async fn a_request_without_a_token_is_rejected_before_the_protocol() {
        let (status, headers, body) = send(post().body(Body::from("{}")).expect("a request")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            headers.get(WWW_AUTHENTICATE),
            Some(&HeaderValue::from_static("Bearer"))
        );
        assert_eq!(body["code"], "unauthorized");
    }

    #[tokio::test]
    async fn a_wrong_token_is_rejected() {
        let (status, _, body) = send(
            post()
                .header(AUTHORIZATION, "Bearer definitely-not-the-token")
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], "unauthorized");
    }

    #[tokio::test]
    async fn a_non_bearer_scheme_is_rejected() {
        let (status, _, _) = send(
            post()
                .header(AUTHORIZATION, format!("Basic {EXAMPLE_TOKEN}"))
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_disallowed_origin_is_rejected_even_with_a_valid_token() {
        let (status, _, body) = send(
            post()
                .header(AUTHORIZATION, format!("Bearer {EXAMPLE_TOKEN}"))
                .header(ORIGIN, "https://evil.example")
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], "forbidden_origin");
    }

    #[tokio::test]
    async fn an_opaque_origin_is_rejected() {
        let (status, _, body) = send(
            post()
                .header(AUTHORIZATION, format!("Bearer {EXAMPLE_TOKEN}"))
                .header(ORIGIN, "null")
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], "forbidden_origin");
    }

    #[tokio::test]
    async fn an_allowed_origin_and_token_reach_the_protocol_handler() {
        let (status, _, body) = send(
            post()
                .header(AUTHORIZATION, format!("Bearer {EXAMPLE_TOKEN}"))
                .header(ORIGIN, "http://localhost:5173")
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_reached_the_protocol(status, &body);
    }

    #[tokio::test]
    async fn a_client_without_an_origin_header_reaches_the_protocol_handler() {
        // What a CLI or a desktop client sends: no Origin at all.
        let (status, _, body) = send(
            post()
                .header(AUTHORIZATION, format!("Bearer {EXAMPLE_TOKEN}"))
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_reached_the_protocol(status, &body);
    }

    #[tokio::test]
    async fn an_unauthenticated_request_does_not_learn_the_origin_verdict() {
        // Authentication comes first: a caller without a token gets the same
        // answer whatever it puts in Origin, so the allowlist cannot be probed.
        let (status, _, body) = send(
            post()
                .header(ORIGIN, "https://evil.example")
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], "unauthorized");
    }

    #[tokio::test]
    async fn a_duplicate_origin_header_is_rejected() {
        // The first value is on the allowlist; the second must not be able to
        // travel to the transport unvetted.
        let (status, _, body) = send(
            post()
                .header(AUTHORIZATION, format!("Bearer {EXAMPLE_TOKEN}"))
                .header(ORIGIN, "http://localhost:5173")
                .header(ORIGIN, "https://evil.example")
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], "forbidden_origin");
    }

    #[tokio::test]
    async fn a_duplicate_authorization_header_is_rejected() {
        let (status, _, _) = send(
            post()
                .header(AUTHORIZATION, format!("Bearer {EXAMPLE_TOKEN}"))
                .header(AUTHORIZATION, "Bearer another-token")
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn the_bind_address_is_an_allowed_host() {
        // `SPIKE_MCP_BIND` accepts any loopback address, so the transport's
        // Host list has to follow it instead of a hard-coded 127.0.0.1.
        let mut custom = config();
        custom.bind = "127.0.0.2:8765".parse().expect("a valid bind address");
        let (status, _, body) = send_with(
            custom,
            post()
                .header(HOST, "127.0.0.2:8765")
                .header(AUTHORIZATION, format!("Bearer {EXAMPLE_TOKEN}"))
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_reached_the_protocol(status, &body);
    }

    #[tokio::test]
    async fn a_foreign_host_is_refused_by_the_transport() {
        let (status, text) = send_text(
            config(),
            post()
                .header(HOST, "evil.example")
                .header(AUTHORIZATION, format!("Bearer {EXAMPLE_TOKEN}"))
                .body(Body::from("{}"))
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(text.contains("Host"), "{text}");
    }

    #[tokio::test]
    async fn a_browser_preflight_is_refused_and_no_cors_headers_are_sent() {
        // Pinned on purpose: the spike has no CORS support, so a browser stops
        // at its preflight (which carries no Authorization). The Origin
        // allowlist therefore only constrains requests that reach the guard;
        // browser clients are out of scope, and the README says so.
        let (status, headers, _) = send(
            Request::builder()
                .method("OPTIONS")
                .uri(MCP_PATH)
                .header(ORIGIN, "http://localhost:5173")
                .header("access-control-request-method", "POST")
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(headers.get("access-control-allow-origin").is_none());
    }

    #[tokio::test]
    async fn an_unknown_path_is_a_json_404_without_authentication() {
        let (status, _, body) = send(
            Request::get("/admin")
                .body(Body::empty())
                .expect("a request"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["code"], "not_found");
    }
}
