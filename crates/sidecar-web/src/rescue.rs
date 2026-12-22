//! Phone rescue, web side.
//!
//! - **Dashboard API** (signed in, behind Caddy and Authelia): `/api/rescue*` shows and
//!   changes the rescue hotspot and the Bluetooth remote, and runs rescue commands.
//! - **Rescue page** (no sign-in): a second listener on the rescue hotspot's address,
//!   `10.42.99.1:8099` (the firewall sends port 80 there and drops 8099 everywhere else).
//!   Reaching it takes the hotspot's WPA2 password. It can only send the closed list of
//!   rescue commands; it can't reach notes, files or settings.
//! - **Remote page** (`/remote/`): the same page talking Web Bluetooth instead, for a paired
//!   Android phone. It's static, so it can also be hosted anywhere (GitHub Pages).

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sidecar_proto::{Request as HelperRequest, RescueCommand, RescueVia};

use crate::security::{same_origin_writes, security_headers};
use crate::{helper, AppState};

/// Same as `sidecar_net::firewall::RESCUE_ADDRESS` (the firewall redirects port 80 here).
pub const RESCUE_ADDRESS: &str = "10.42.99.1";
pub const RESCUE_PORT: u16 = 8099;

const REMOTE_HTML: &str = include_str!("../static/rescue/remote.html");
const HOTSPOT_HTML: &str = include_str!("../static/rescue/hotspot.html");
const RESCUE_JS: &str = include_str!("../static/rescue/rescue.js");
const RESCUE_CSS: &str = include_str!("../static/rescue/rescue.css");
/// The rescue pages' own icons (design/build_icons.py): the dashboard's need a sign-in.
const RESCUE_ICONS: &str = include_str!("../static/rescue/icons.svg");
const FAVICON: &str = include_str!("../static/icon-small.svg");

fn js() -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        RESCUE_JS,
    )
        .into_response()
}
fn css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        RESCUE_CSS,
    )
        .into_response()
}

fn svg(body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "image/svg+xml")], body).into_response()
}

/// Routes for the signed-in dashboard (merged into the protected router).
pub fn dashboard_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/rescue", get(status))
        .route("/api/rescue/settings", put(settings))
        .route("/api/rescue/pairing", post(pairing))
        .route("/api/rescue/forget", post(forget))
        .route("/api/rescue/command", post(dashboard_command))
        .route("/remote/", get(|| async { Html(REMOTE_HTML) }))
        .route("/remote/rescue.js", get(|| async { js() }))
        .route("/remote/rescue.css", get(|| async { css() }))
        .route("/remote/icons.svg", get(|| async { svg(RESCUE_ICONS) }))
        .route("/remote/favicon.svg", get(|| async { svg(FAVICON) }))
}

async fn call(state: &AppState, req: HelperRequest) -> Response {
    if let Err(msg) = req.validate() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response();
    }
    helper::call(&state.helper_socket, &req)
        .await
        .into_response()
}

async fn status(State(state): State<Arc<AppState>>) -> Response {
    call(&state, HelperRequest::RescueStatus).await
}

#[derive(Deserialize)]
struct SettingsIn {
    #[serde(default)]
    auto_hotspot: Option<bool>,
    #[serde(default)]
    bluetooth: Option<bool>,
}

async fn settings(State(state): State<Arc<AppState>>, Json(b): Json<SettingsIn>) -> Response {
    call(
        &state,
        HelperRequest::RescueSettings {
            auto_hotspot: b.auto_hotspot,
            bluetooth: b.bluetooth,
        },
    )
    .await
}

#[derive(Deserialize)]
struct PairingIn {
    open: bool,
}

async fn pairing(State(state): State<Arc<AppState>>, Json(b): Json<PairingIn>) -> Response {
    call(&state, HelperRequest::BluetoothPairing { open: b.open }).await
}

#[derive(Deserialize)]
struct ForgetIn {
    address: String,
}

async fn forget(State(state): State<Arc<AppState>>, Json(b): Json<ForgetIn>) -> Response {
    call(
        &state,
        HelperRequest::BluetoothForget { address: b.address },
    )
    .await
}

async fn dashboard_command(
    State(state): State<Arc<AppState>>,
    Json(command): Json<RescueCommand>,
) -> Response {
    call(
        &state,
        HelperRequest::Rescue {
            command,
            via: RescueVia::Dashboard,
        },
    )
    .await
}

// ------------------------------------------------------------------ rescue hotspot page

/// The router served on the rescue hotspot.
pub fn hotspot_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(HOTSPOT_HTML) }))
        .route("/rescue.js", get(|| async { js() }))
        .route("/rescue.css", get(|| async { css() }))
        .route("/icons.svg", get(|| async { svg(RESCUE_ICONS) }))
        .route("/favicon.svg", get(|| async { svg(FAVICON) }))
        .route("/cmd", post(hotspot_command))
        // Phones probing for a captive portal get the rescue page.
        .fallback(get(|| async { Html(HOTSPOT_HTML) }))
        .layer(middleware::from_fn(same_origin_writes))
        .layer(middleware::from_fn(only_rescue_host))
        .layer(middleware::from_fn_with_state(
            crate::security::dashboard_policy(None),
            security_headers,
        ))
        .layer(axum::extract::DefaultBodyLimit::max(4096))
        .with_state(state)
}

/// Refuses requests for any other host name, so a web page on another site can't reach the
/// rescue page through DNS rebinding.
async fn only_rescue_host(req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let bare = host.strip_suffix(":80").unwrap_or(host);
    if bare != RESCUE_ADDRESS && host != format!("{RESCUE_ADDRESS}:{RESCUE_PORT}") {
        // Captive-portal probes use other names: send them to the page by address.
        if req.method() == axum::http::Method::GET {
            return (
                StatusCode::FOUND,
                [(header::LOCATION, format!("http://{RESCUE_ADDRESS}/"))],
            )
                .into_response();
        }
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    next.run(req).await
}

async fn hotspot_command(
    State(state): State<Arc<AppState>>,
    Json(command): Json<RescueCommand>,
) -> Response {
    call(
        &state,
        HelperRequest::Rescue {
            command,
            via: RescueVia::Hotspot,
        },
    )
    .await
}

/// Listens on the rescue hotspot's address. `IP_FREEBIND` lets it bind before the hotspot
/// (and so the address) exists; it starts answering as soon as the hotspot comes up.
pub async fn serve_hotspot(state: Arc<AppState>, addr: SocketAddr) -> Result<()> {
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )?;
    socket.set_reuse_address(true)?;
    socket.set_freebind_v4(true).context("IP_FREEBIND")?;
    socket.set_nonblocking(true)?;
    socket
        .bind(&addr.into())
        .with_context(|| format!("binding {addr}"))?;
    socket.listen(32)?;
    let listener = tokio::net::TcpListener::from_std(socket.into())?;
    tracing::info!(%addr, "rescue page listening (answers once the rescue hotspot is up)");
    axum::serve(listener, hotspot_router(state)).await?;
    Ok(())
}
