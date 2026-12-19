//! `sidecar-web`: Sidecar's unprivileged web app.
//!
//! It listens on localhost only. Caddy sits in front of it, and Authelia (through Caddy's
//! `forward_auth`) decides who gets in and passes the signed-in user in `Remote-User`.
//! Anything that needs system privileges goes to `sidecar-helper` over its Unix socket.

mod helper;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sidecar_proto::Request as HelperRequest;

const INDEX_HTML: &str = include_str!("../static/index.html");
/// Design tokens, generated from design/tokens.json by design/build_tokens.py.
const TOKENS_CSS: &str = include_str!("../static/tokens.css");
/// Base styles and shared components built on the tokens.
const SIDECAR_CSS: &str = include_str!("../static/sidecar.css");

#[derive(Clone)]
pub struct AppState {
    helper_socket: PathBuf,
    logout_url: Option<String>,
    require_remote_user: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sidecar_web=info".into()),
        )
        .init();

    let listen: SocketAddr = env_or("SIDECAR_LISTEN", "127.0.0.1:8080")
        .parse()
        .context("SIDECAR_LISTEN must be host:port")?;
    let state = AppState {
        helper_socket: env_or("SIDECAR_HELPER_SOCKET", sidecar_proto::DEFAULT_SOCKET_PATH).into(),
        logout_url: std::env::var("SIDECAR_LOGOUT_URL")
            .ok()
            .filter(|s| !s.is_empty()),
        require_remote_user: env_or("SIDECAR_REQUIRE_REMOTE_USER", "1") != "0",
    };
    if !state.require_remote_user {
        tracing::warn!("SIDECAR_REQUIRE_REMOTE_USER=0: requests without a signed-in user are allowed (development only)");
    }

    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    tracing::info!(%listen, "sidecar-web listening");
    axum::serve(listener, app(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

pub fn app(state: AppState) -> Router {
    let state = Arc::new(state);
    let protected = Router::new()
        .route("/", get(index))
        .route("/assets/tokens.css", get(|| async { css(TOKENS_CSS) }))
        .route("/assets/sidecar.css", get(|| async { css(SIDECAR_CSS) }))
        .route("/api/me", get(me))
        .route("/api/wifi", get(wifi))
        .route("/api/tailscale", get(tailscale))
        .layer(middleware::from_fn_with_state(state.clone(), require_user));
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(protected)
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

/// Defence in depth: Caddy only forwards requests Authelia approved, and those always carry
/// `Remote-User`. Refuse anything without it, in case something reaches the port directly.
async fn require_user(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    if state.require_remote_user && remote_user(req.headers()).is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            "sign in through Sidecar's front door",
        )
            .into_response();
    }
    next.run(req).await
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'",
        ),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn remote_user(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("remote-user")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

fn css(body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], body).into_response()
}

#[derive(Serialize)]
struct Me {
    user: Option<String>,
    name: Option<String>,
    logout_url: Option<String>,
}

async fn me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<Me> {
    let name = headers
        .get("remote-name")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Json(Me {
        user: remote_user(&headers).map(str::to_owned),
        name,
        logout_url: state.logout_url.clone(),
    })
}

#[derive(Deserialize)]
struct WifiQuery {
    #[serde(default)]
    rescan: bool,
}

async fn wifi(State(state): State<Arc<AppState>>, Query(q): Query<WifiQuery>) -> Response {
    helper::call(
        &state.helper_socket,
        &HelperRequest::WifiList { rescan: q.rescan },
    )
    .await
    .into_response()
}

async fn tailscale(State(state): State<Arc<AppState>>) -> Response {
    helper::call(&state.helper_socket, &HelperRequest::TailscaleStatus)
        .await
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn state(require: bool) -> AppState {
        AppState {
            helper_socket: "/nonexistent/helper.sock".into(),
            logout_url: Some("https://auth.example/logout".into()),
            require_remote_user: require,
        }
    }

    async fn get(app: Router, uri: &str, user: Option<&str>) -> (StatusCode, String) {
        let mut req = axum::http::Request::builder().uri(uri);
        if let Some(u) = user {
            req = req.header("Remote-User", u);
        }
        let res = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn requires_signed_in_user() {
        let (s, _) = get(app(state(true)), "/", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _) = get(app(state(true)), "/api/me", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, body) = get(app(state(true)), "/healthz", None).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "ok"));
    }

    #[tokio::test]
    async fn me_reports_user() {
        let (s, body) = get(app(state(true)), "/api/me", Some("karl")).await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["user"], "karl");
        assert_eq!(v["logout_url"], "https://auth.example/logout");
    }

    #[tokio::test]
    async fn helper_down_is_503() {
        let (s, body) = get(app(state(true)), "/api/wifi", Some("karl")).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("helper"), "{body}");
    }

    #[tokio::test]
    async fn serves_design_tokens() {
        let (s, body) = get(app(state(true)), "/assets/tokens.css", Some("karl")).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("--sc-color-accent"), "{body}");
        let (s, _) = get(app(state(true)), "/assets/sidecar.css", Some("karl")).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = get(app(state(true)), "/assets/tokens.css", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn stylesheets_use_only_defined_tokens() {
        let defined: std::collections::HashSet<&str> = TOKENS_CSS
            .lines()
            .filter_map(|l| l.trim().strip_prefix("--sc-"))
            .filter_map(|l| l.split(':').next())
            .collect();
        for (name, css) in [("sidecar.css", SIDECAR_CSS), ("index.html", INDEX_HTML)] {
            for used in css.split("var(--sc-").skip(1) {
                let token = used.split([')', ',']).next().unwrap();
                assert!(
                    defined.contains(token),
                    "{name} uses undefined token --sc-{token}"
                );
            }
        }
    }
}
