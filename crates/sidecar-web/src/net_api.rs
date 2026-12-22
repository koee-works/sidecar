//! `/api/net/*`: confirming or undoing network changes, and the VPNs (Tailscale or Headscale,
//! WireGuard, OpenVPN, NetBird, ZeroTier).
//!
//! Status comes from `GET /api/network` (the helper's `network_status`), and joining Wi-Fi
//! from `POST /api/wifi/connect`; both live in `api.rs`. Every call that can cut the browser
//! off answers with a pending change:
//!
//! ```json
//! {"id": 3, "token": "9f…", "description": "Join Wi-Fi \"Cafe\"", "rollback_in_secs": 60}
//! ```
//!
//! The page then keeps calling `POST /api/net/confirm` with `{id, token}` until one gets
//! through (proof the browser still reaches the dashboard), or the Pi rolls back on its own.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sidecar_proto::{ExitNodeChoice, Request as HelperRequest};

use crate::{helper, AppState};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/net/confirm", post(confirm))
        .route("/api/net/rollback", post(rollback))
        .route("/api/net/tailscale/up", post(tailscale_up))
        .route("/api/net/tailscale/down", post(tailscale_down))
        .route("/api/net/tailscale/prefs", post(tailscale_prefs))
        .route("/api/net/wireguard", post(wireguard_import))
        .route("/api/net/openvpn", post(openvpn_import))
        .route("/api/net/netbird/up", post(netbird_up))
        .route("/api/net/settings", post(net_settings))
        .route("/api/net/zerotier/join", post(zerotier_join))
        .route("/api/net/zerotier/leave", post(zerotier_leave))
        .route("/api/net/vpn/{name}/up", post(vpn_up))
        .route("/api/net/vpn/{name}/down", post(vpn_down))
        .route("/api/net/vpn/{name}", delete(vpn_delete))
        .route("/api/net/portal", post(portal_sign_in))
}

async fn call(state: &AppState, req: HelperRequest) -> Response {
    if let Err(msg) = req.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": msg, "code": "invalid" })),
        )
            .into_response();
    }
    helper::call(&state.helper_socket, &req)
        .await
        .into_response()
}

#[derive(Deserialize)]
struct ConfirmIn {
    id: u64,
    token: String,
}

async fn confirm(State(state): State<Arc<AppState>>, Json(b): Json<ConfirmIn>) -> Response {
    call(
        &state,
        HelperRequest::ConfirmChange {
            id: b.id,
            token: b.token,
        },
    )
    .await
}

#[derive(Deserialize)]
struct RollbackIn {
    id: u64,
}

async fn rollback(State(state): State<Arc<AppState>>, Json(b): Json<RollbackIn>) -> Response {
    call(&state, HelperRequest::RollbackChange { id: b.id }).await
}

#[derive(Deserialize, Default)]
struct TailscaleUpIn {
    /// A Headscale server; `null` keeps the current server.
    #[serde(default)]
    login_server: Option<String>,
    /// Signs in without a browser.
    #[serde(default)]
    auth_key: Option<String>,
}

/// The body is optional, so older pages that POST nothing keep working.
async fn tailscale_up(State(state): State<Arc<AppState>>, body: axum::body::Bytes) -> Response {
    let b: TailscaleUpIn = if body.iter().all(u8::is_ascii_whitespace) {
        TailscaleUpIn::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(b) => b,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "expected JSON {login_server?, auth_key?}", "code": "invalid" })),
                )
                    .into_response()
            }
        }
    };
    call(
        &state,
        HelperRequest::TailscaleUp {
            login_server: b.login_server.filter(|s| !s.trim().is_empty()),
            auth_key: b.auth_key.filter(|s| !s.trim().is_empty()),
        },
    )
    .await
}

#[derive(Deserialize)]
struct SettingsIn {
    #[serde(default)]
    dashboard_on_networks: Option<bool>,
    #[serde(default)]
    kill_switch: Option<bool>,
}

/// Network settings; answers a pending change.
async fn net_settings(State(state): State<Arc<AppState>>, Json(b): Json<SettingsIn>) -> Response {
    call(
        &state,
        HelperRequest::NetSettingsSet {
            dashboard_on_networks: b.dashboard_on_networks,
            kill_switch: b.kill_switch,
        },
    )
    .await
}

#[derive(Deserialize)]
struct PortalIn {
    open: bool,
}

/// Captive portal sign-in: `{"open": true}` answers `{url, expires_in_secs}`; the page opens
/// `url` in a new tab (the portal's page, fetched through the Sidecar).
async fn portal_sign_in(State(state): State<Arc<AppState>>, Json(b): Json<PortalIn>) -> Response {
    call(&state, HelperRequest::PortalSignIn { open: b.open }).await
}

#[derive(Deserialize)]
struct ZerotierJoinIn {
    network_id: String,
    #[serde(default)]
    allow_default: bool,
}

async fn zerotier_join(
    State(state): State<Arc<AppState>>,
    Json(b): Json<ZerotierJoinIn>,
) -> Response {
    call(
        &state,
        HelperRequest::ZerotierJoin {
            network_id: b.network_id.trim().to_ascii_lowercase(),
            allow_default: b.allow_default,
        },
    )
    .await
}

#[derive(Deserialize)]
struct ZerotierLeaveIn {
    network_id: String,
}

async fn zerotier_leave(
    State(state): State<Arc<AppState>>,
    Json(b): Json<ZerotierLeaveIn>,
) -> Response {
    call(
        &state,
        HelperRequest::ZerotierLeave {
            network_id: b.network_id.trim().to_ascii_lowercase(),
        },
    )
    .await
}

async fn tailscale_down(State(state): State<Arc<AppState>>) -> Response {
    call(&state, HelperRequest::TailscaleDown).await
}

#[derive(Deserialize)]
struct PrefsIn {
    #[serde(default)]
    accept_routes: Option<bool>,
    #[serde(default)]
    exit_node: ExitNodeChoice,
}

async fn tailscale_prefs(State(state): State<Arc<AppState>>, Json(b): Json<PrefsIn>) -> Response {
    call(
        &state,
        HelperRequest::TailscaleSetPrefs {
            accept_routes: b.accept_routes,
            exit_node: b.exit_node,
        },
    )
    .await
}

#[derive(Deserialize)]
struct WireguardIn {
    name: String,
    config: String,
}

async fn wireguard_import(
    State(state): State<Arc<AppState>>,
    Json(b): Json<WireguardIn>,
) -> Response {
    call(
        &state,
        HelperRequest::WireguardImport {
            name: b.name,
            config: b.config,
        },
    )
    .await
}

#[derive(Deserialize)]
struct OpenvpnIn {
    name: String,
    config: String,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

async fn openvpn_import(State(state): State<Arc<AppState>>, Json(b): Json<OpenvpnIn>) -> Response {
    call(
        &state,
        HelperRequest::OpenvpnImport {
            name: b.name,
            config: b.config,
            username: b.username.filter(|s| !s.is_empty()),
            password: b.password.filter(|s| !s.is_empty()),
        },
    )
    .await
}

#[derive(Deserialize, Default)]
struct NetbirdIn {
    #[serde(default)]
    setup_key: Option<String>,
    #[serde(default)]
    management_url: Option<String>,
}

async fn netbird_up(State(state): State<Arc<AppState>>, Json(b): Json<NetbirdIn>) -> Response {
    call(
        &state,
        HelperRequest::NetbirdUp {
            setup_key: b.setup_key.filter(|s| !s.is_empty()),
            management_url: b.management_url.filter(|s| !s.is_empty()),
        },
    )
    .await
}

async fn vpn_up(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    call(&state, HelperRequest::VpnActivate { name }).await
}

async fn vpn_down(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    call(&state, HelperRequest::VpnDeactivate { name }).await
}

async fn vpn_delete(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    call(&state, HelperRequest::VpnDelete { name }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::{KdfParams, Vault};
    use axum::body::Body;
    use http_body_util::BodyExt;
    use sidecar_proto::{PendingChange, Response as HelperResponse};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;
    use tower::ServiceExt;

    /// A stand-in helper that answers the networking actions and records what it got.
    fn fake_helper(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("helper.sock");
        let listener = UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (r, mut w) = stream.into_split();
                let mut line = String::new();
                BufReader::new(r).read_line(&mut line).await.unwrap();
                let req: HelperRequest = serde_json::from_str(line.trim()).unwrap();
                let resp = match req {
                    HelperRequest::ConfirmChange { id, token } if token == "good" => {
                        HelperResponse::ChangeConfirmed { id }
                    }
                    HelperRequest::ConfirmChange { .. } => {
                        HelperResponse::error("confirmation token does not match")
                    }
                    HelperRequest::RollbackChange { id } => HelperResponse::ChangeRolledBack { id },
                    HelperRequest::TailscaleUp {
                        login_server,
                        auth_key: None,
                    } => HelperResponse::TailscaleLogin {
                        backend_state: "NeedsLogin".into(),
                        auth_url: Some(format!(
                            "{}/a/x",
                            login_server.unwrap_or("https://login.tailscale.com".into())
                        )),
                    },
                    HelperRequest::TailscaleUp { .. } => HelperResponse::TailscaleLogin {
                        backend_state: "Running".into(),
                        auth_url: None,
                    },
                    HelperRequest::WireguardImport { .. }
                    | HelperRequest::OpenvpnImport { .. }
                    | HelperRequest::VpnDelete { .. }
                    | HelperRequest::PortalSignIn { open: false } => HelperResponse::Done,
                    HelperRequest::PortalSignIn { open: true } => {
                        HelperResponse::PortalSignIn(sidecar_proto::PortalSignIn {
                            url: "http://10.12.194.1:8098/".into(),
                            expires_in_secs: 600,
                        })
                    }
                    HelperRequest::NetbirdUp {
                        setup_key: None, ..
                    } => HelperResponse::NetbirdLogin {
                        status: "NeedsLogin".into(),
                        auth_url: Some("https://login.netbird.io/activate?user_code=X".into()),
                        user_code: Some("X".into()),
                    },
                    other => HelperResponse::ChangePending(PendingChange {
                        id: 7,
                        token: Some("good".into()),
                        description: other.to_string(),
                        rollback_in_secs: 60,
                    }),
                };
                let mut out = serde_json::to_vec(&resp).unwrap();
                out.push(b'\n');
                w.write_all(&out).await.unwrap();
            }
        });
        path
    }

    fn app(socket: std::path::PathBuf, tmp: &std::path::Path) -> Router {
        let state = Arc::new(AppState {
            helper_socket: socket,
            logout_url: None,
            require_remote_user: true,
            setup_any_address: false,
            vault: Vault::new(
                tmp.join("vault"),
                KdfParams {
                    memory_kib: 1024,
                    iterations: 1,
                    parallelism: 1,
                },
                Duration::from_secs(600),
            ),
            files: crate::files::Files::new(&tmp.join("vault")),
            drives: crate::drives::Drives::new("/nonexistent"),
            prefs: crate::prefs::PrefsStore::new(tmp.join("prefs.json")),
            hostlink: sidecar_hostlink::HostLink::new(
                sidecar_hostlink::TransferStore::new(tmp.join("transfer"), 1_000, 10_000),
                sidecar_hostlink::LinkSources::for_interface("usb-test"),
            ),
            addons: crate::addons::Addons::new(
                "/nonexistent/addons.sock".into(),
                tmp.join("addons"),
                None,
            ),
            sessions: crate::remote::Sessions::default(),
        });
        crate::api::router(state)
    }

    async fn post(
        app: &Router,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("Remote-User", "karl")
            .header("Sec-Fetch-Site", "same-origin")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[tokio::test]
    async fn pending_change_flow() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app(fake_helper(tmp.path()), tmp.path());

        let (s, v) = post(
            &app,
            "/api/wifi/connect",
            json!({"ssid": "Cafe", "passphrase": "password1"}),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["id"], 7);
        assert_eq!(v["token"], "good");
        assert_eq!(v["rollback_in_secs"], 60);

        let (s, v) = post(&app, "/api/net/confirm", json!({"id": 7, "token": "good"})).await;
        assert_eq!((s, v["confirmed"].as_u64()), (StatusCode::OK, Some(7)));
        let (s, v) = post(&app, "/api/net/confirm", json!({"id": 7, "token": "bad"})).await;
        assert_eq!(s, StatusCode::BAD_GATEWAY);
        assert!(v["error"].as_str().unwrap().contains("token"));
        let (s, v) = post(&app, "/api/net/rollback", json!({"id": 7})).await;
        assert_eq!((s, v["rolled_back"].as_u64()), (StatusCode::OK, Some(7)));
    }

    #[tokio::test]
    async fn portal_sign_in_route() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app(fake_helper(tmp.path()), tmp.path());
        let (s, v) = post(&app, "/api/net/portal", json!({"open": true})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["url"], "http://10.12.194.1:8098/");
        assert_eq!(v["expires_in_secs"], 600);
        let (s, v) = post(&app, "/api/net/portal", json!({"open": false})).await;
        assert_eq!((s, v["ok"].as_bool()), (StatusCode::OK, Some(true)));
    }

    #[tokio::test]
    async fn vpn_routes() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app(fake_helper(tmp.path()), tmp.path());

        let (s, v) = post(&app, "/api/net/tailscale/up", json!({})).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["auth_url"], "https://login.tailscale.com/a/x");

        let (s, v) = post(
            &app,
            "/api/net/tailscale/prefs",
            json!({"accept_routes": true, "exit_node": {"mode": "use", "ip": "100.64.0.2"}}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(v["description"].as_str().unwrap().contains("100.64.0.2"));

        let (s, v) = post(
            &app,
            "/api/net/wireguard",
            json!({"name": "home", "config": "[Interface]"}),
        )
        .await;
        assert_eq!((s, v["ok"].as_bool()), (StatusCode::OK, Some(true)));
        let (s, _) = post(
            &app,
            "/api/net/wireguard",
            json!({"name": "bad name", "config": "[Interface]"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        let (s, v) = post(&app, "/api/net/vpn/home/up", json!({})).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["id"], 7);
        let (s, _) = post(&app, "/api/net/vpn/..%2Fetc/up", json!({})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        let (s, v) = post(
            &app,
            "/api/net/openvpn",
            json!({"name": "work", "config": "client", "username": "me", "password": "pw"}),
        )
        .await;
        assert_eq!((s, v["ok"].as_bool()), (StatusCode::OK, Some(true)));
        let (s, _) = post(
            &app,
            "/api/net/openvpn",
            json!({"name": "tailscale", "config": "client"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "reserved name");

        let (s, v) = post(&app, "/api/net/netbird/up", json!({})).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["user_code"], "X");
        assert!(v["auth_url"].as_str().unwrap().starts_with("https://"));
        let (s, v) = post(&app, "/api/net/netbird/up", json!({"setup_key": "KEY-1"})).await;
        assert_eq!(s, StatusCode::OK);
        assert!(v["description"].is_string());
        let (s, _) = post(
            &app,
            "/api/net/netbird/up",
            json!({"management_url": "http://plain"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, v) = post(&app, "/api/net/vpn/netbird/down", json!({})).await;
        assert_eq!((s, v["id"].as_u64()), (StatusCode::OK, Some(7)));

        // Headscale: a custom server, with or without an auth key.
        let (s, v) = post(
            &app,
            "/api/net/tailscale/up",
            json!({"login_server": "https://hs.example.net"}),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["auth_url"], "https://hs.example.net/a/x");
        let (s, v) = post(
            &app,
            "/api/net/tailscale/up",
            json!({"login_server": "https://hs.example.net", "auth_key": "hskey-abc"}),
        )
        .await;
        assert_eq!(
            (s, v["backend_state"].as_str()),
            (StatusCode::OK, Some("Running"))
        );
        let (s, _) = post(
            &app,
            "/api/net/tailscale/up",
            json!({"login_server": "http://hs.example.net"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "plain http refused");

        // ZeroTier.
        let (s, v) = post(
            &app,
            "/api/net/zerotier/join",
            json!({"network_id": "8056C2E21C000001"}),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(v["description"]
            .as_str()
            .unwrap()
            .contains("8056c2e21c000001"));
        let (s, _) = post(
            &app,
            "/api/net/zerotier/join",
            json!({"network_id": "nope"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, v) = post(
            &app,
            "/api/net/zerotier/leave",
            json!({"network_id": "8056c2e21c000001"}),
        )
        .await;
        assert_eq!((s, v["id"].as_u64()), (StatusCode::OK, Some(7)));

        let (s, v) = post(
            &app,
            "/api/net/settings",
            json!({"dashboard_on_networks": true}),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(v["description"]
            .as_str()
            .unwrap()
            .contains("net_settings_set"));
    }

    #[tokio::test]
    async fn tailscale_up_without_body() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app(fake_helper(tmp.path()), tmp.path());
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/api/net/tailscale/up")
            .header("Remote-User", "karl")
            .header("Sec-Fetch-Site", "same-origin")
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn cross_site_confirm_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app(fake_helper(tmp.path()), tmp.path());
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/api/net/confirm")
            .header("Remote-User", "karl")
            .header("Sec-Fetch-Site", "cross-site")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"id":7,"token":"good"}"#))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }
}
