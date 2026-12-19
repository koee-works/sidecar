//! Routes: the page, its assets, and the JSON API.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sidecar_proto::Request as HelperRequest;

use crate::notes::{self, NoteInput, NotesError};
use crate::security::{remote_user, require_user, same_origin_writes, security_headers};
use crate::vault::{UnlockError, VaultError, VaultMode, VaultState};
use crate::{helper, AppState};

const INDEX_HTML: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const APP_CSS: &str = include_str!("../static/app.css");
const SETUP_HTML: &str = include_str!("../static/setup.html");
const SETUP_JS: &str = include_str!("../static/setup.js");
const MANIFEST: &str = include_str!("../static/manifest.webmanifest");
const SERVICE_WORKER: &str = include_str!("../static/sw.js");
const ICON_SVG: &str = include_str!("../static/icon.svg");
const ICON_192: &[u8] = include_bytes!("../static/icon-192.png");
const ICON_512: &[u8] = include_bytes!("../static/icon-512.png");
const ICON_MASKABLE_192: &[u8] = include_bytes!("../static/icon-maskable-192.png");
const ICON_MASKABLE_512: &[u8] = include_bytes!("../static/icon-maskable-512.png");
const APPLE_TOUCH_ICON: &[u8] = include_bytes!("../static/apple-touch-icon.png");

/// Largest request body: a full-size note plus JSON overhead.
const BODY_LIMIT: usize = notes::MAX_BODY_BYTES * 2 + 16 * 1024;

pub fn router(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route("/", get(index))
        .route("/assets/app.js", get(app_js))
        .route("/assets/app.css", get(app_css))
        .route("/api/me", get(me))
        // Cheap liveness check: the dashboard hides vault content when this stops answering.
        .route("/api/alive", get(|| async { StatusCode::NO_CONTENT }))
        .route("/api/vault", get(vault_status))
        .route("/api/vault/setup", post(vault_setup))
        .route("/api/vault/unlock", post(vault_unlock))
        .route("/api/vault/lock", post(vault_lock))
        .route("/api/vault/recover", post(vault_recover))
        .route("/api/vault/recovery-key", post(vault_new_recovery_key))
        .route("/api/notes", get(notes_list).post(notes_create))
        .route(
            "/api/notes/{id}",
            get(notes_get).put(notes_update).delete(notes_delete),
        )
        .route("/api/markdown", post(markdown))
        .route("/api/network", get(network))
        .route("/api/wifi", get(wifi))
        .route("/api/wifi/connect", post(wifi_connect))
        .route("/api/tailscale", get(tailscale))
        .merge(state.hostlink.clone().router())
        .layer(middleware::from_fn_with_state(state.clone(), require_user));
    // Static files the browser fetches without cookies when installing the app. They hold
    // nothing private; Caddy lets the same paths through without sign-in.
    let public = Router::new()
        .route(
            "/manifest.webmanifest",
            get(|| async { asset("application/manifest+json", MANIFEST.as_bytes()) }),
        )
        .route(
            "/sw.js",
            get(|| async { asset("text/javascript; charset=utf-8", SERVICE_WORKER.as_bytes()) }),
        )
        .route(
            "/assets/icon.svg",
            get(|| async { asset("image/svg+xml", ICON_SVG.as_bytes()) }),
        )
        .route(
            "/assets/icon-192.png",
            get(|| async { asset("image/png", ICON_192) }),
        )
        .route(
            "/assets/icon-512.png",
            get(|| async { asset("image/png", ICON_512) }),
        )
        .route(
            "/assets/icon-maskable-192.png",
            get(|| async { asset("image/png", ICON_MASKABLE_192) }),
        )
        .route(
            "/assets/icon-maskable-512.png",
            get(|| async { asset("image/png", ICON_MASKABLE_512) }),
        )
        .route(
            "/assets/apple-touch-icon.png",
            get(|| async { asset("image/png", APPLE_TOUCH_ICON) }),
        )
        // First-boot setup, before any sign-in user exists. The handlers refuse once one does.
        .route("/setup", get(|| async { Html(SETUP_HTML) }))
        .route(
            "/assets/setup.js",
            get(|| async { asset("text/javascript; charset=utf-8", SETUP_JS.as_bytes()) }),
        )
        .route("/assets/setup.css", get(app_css))
        .route(
            "/api/setup",
            get(crate::setup::status).post(crate::setup::create),
        );
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(public)
        .merge(protected)
        .layer(middleware::from_fn(same_origin_writes))
        .layer(middleware::from_fn(security_headers))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(state)
}

// ---------------------------------------------------------------------------- page

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn app_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        APP_JS,
    )
}

fn asset(content_type: &'static str, body: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            // The service worker must always be re-checked; icons and the manifest rarely change.
            (
                header::CACHE_CONTROL,
                if content_type.starts_with("text/javascript") {
                    "no-cache"
                } else {
                    "public, max-age=86400"
                },
            ),
        ],
        body,
    )
        .into_response()
}

async fn app_css() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], APP_CSS)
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

// ---------------------------------------------------------------------------- errors

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": message.into(), "code": code })),
    )
        .into_response()
}

fn internal(e: impl std::fmt::Debug) -> Response {
    tracing::error!("internal error: {e:?}");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "Something went wrong on the Sidecar. The details are in its log.",
    )
}

fn vault_error(e: VaultError) -> Response {
    match e {
        VaultError::Locked => error(StatusCode::LOCKED, "vault_locked", "The vault is locked."),
        VaultError::Other(e) => internal(e),
    }
}

fn notes_error(e: NotesError) -> Response {
    match e {
        NotesError::Vault(v) => vault_error(v),
        NotesError::NotFound => error(
            StatusCode::NOT_FOUND,
            "not_found",
            "That note doesn't exist.",
        ),
        NotesError::Invalid(msg) => error(StatusCode::BAD_REQUEST, "invalid", msg),
        NotesError::Conflict(current) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "This note changed in another window.",
                "code": "conflict",
                "note": current,
            })),
        )
            .into_response(),
    }
}

/// Runs blocking vault work (key derivation, file I/O) off the async threads.
async fn blocking<T: Send + 'static>(
    state: &Arc<AppState>,
    f: impl FnOnce(&AppState) -> T + Send + 'static,
) -> Result<T, Response> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || f(&state))
        .await
        .map_err(internal)
}

// ---------------------------------------------------------------------------- vault

#[derive(Serialize)]
struct VaultStatus {
    state: VaultState,
    idle_lock_minutes: u64,
    /// "account" or "separate"; absent before the vault exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<VaultMode>,
    has_recovery_key: bool,
}

async fn vault_status(State(state): State<Arc<AppState>>) -> Response {
    match blocking(&state, |s| (s.vault.state(), s.vault.info())).await {
        Err(r) => r,
        Ok((st, info)) => Json(VaultStatus {
            state: st,
            idle_lock_minutes: state.vault.idle_timeout().as_secs() / 60,
            mode: info.map(|i| i.mode),
            has_recovery_key: info.is_some_and(|i| i.has_recovery_key),
        })
        .into_response(),
    }
}

#[derive(Deserialize)]
struct Passphrase {
    passphrase: String,
}

#[derive(Deserialize)]
struct VaultSetupIn {
    passphrase: String,
    /// Defaults to a separate vault passphrase. "account" only changes the unlock screen's
    /// wording: Authelia never shows the app the account password, so it can't be checked.
    #[serde(default)]
    mode: Option<VaultMode>,
}

async fn vault_setup(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VaultSetupIn>,
) -> Response {
    let mode = body.mode.unwrap_or(VaultMode::Separate);
    let result = blocking(&state, move |s| s.vault.setup(&body.passphrase, mode)).await;
    match result {
        Err(r) => r,
        Ok(Ok(recovery_key)) => {
            tracing::info!(?mode, "vault created");
            Json(json!({ "state": "unlocked", "recovery_key": recovery_key })).into_response()
        }
        Ok(Err(e)) => error(StatusCode::BAD_REQUEST, "invalid", format!("{e}")),
    }
}

fn unlock_error(e: UnlockError) -> Response {
    match e {
        UnlockError::WrongPassphrase => {
            tracing::warn!("vault unlock failed: wrong passphrase");
            error(
                StatusCode::FORBIDDEN,
                "wrong_passphrase",
                "That didn't unlock the vault.",
            )
        }
        UnlockError::WrongRecoveryKey => {
            tracing::warn!("vault recovery failed: wrong recovery key");
            error(
                StatusCode::FORBIDDEN,
                "wrong_recovery_key",
                "That recovery key didn't match. Check it against the copy you saved.",
            )
        }
        UnlockError::NoRecoveryKey => error(
            StatusCode::CONFLICT,
            "no_recovery_key",
            "This vault was made before recovery keys existed, so it can only be opened with its passphrase.",
        ),
        UnlockError::Invalid(msg) => error(StatusCode::BAD_REQUEST, "invalid", msg),
        UnlockError::Throttled(wait) => error(
            StatusCode::TOO_MANY_REQUESTS,
            "throttled",
            format!(
                "Too many wrong tries. Try again in {} minutes.",
                wait.as_secs().div_ceil(60)
            ),
        ),
        UnlockError::Other(e) => internal(e),
    }
}

async fn vault_unlock(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Passphrase>,
) -> Response {
    match blocking(&state, move |s| s.vault.unlock(&body.passphrase)).await {
        Err(r) => r,
        Ok(Ok(())) => {
            tracing::info!("vault unlocked");
            Json(json!({ "state": "unlocked" })).into_response()
        }
        Ok(Err(e)) => unlock_error(e),
    }
}

#[derive(Deserialize)]
struct RecoverIn {
    recovery_key: String,
    new_passphrase: String,
}

async fn vault_recover(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RecoverIn>,
) -> Response {
    let result = blocking(&state, move |s| {
        s.vault.recover(&body.recovery_key, &body.new_passphrase)
    })
    .await;
    match result {
        Err(r) => r,
        Ok(Ok(())) => {
            tracing::info!("vault opened with the recovery key; passphrase replaced");
            Json(json!({ "state": "unlocked" })).into_response()
        }
        Ok(Err(e)) => unlock_error(e),
    }
}

async fn vault_new_recovery_key(State(state): State<Arc<AppState>>) -> Response {
    match blocking(&state, |s| s.vault.new_recovery_key()).await {
        Err(r) => r,
        Ok(Ok(recovery_key)) => {
            tracing::info!("new vault recovery key made");
            Json(json!({ "recovery_key": recovery_key })).into_response()
        }
        Ok(Err(e)) => vault_error(e),
    }
}

async fn vault_lock(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    state.vault.lock();
    tracing::info!("vault locked by user");
    Json(json!({ "state": "locked" }))
}

// ---------------------------------------------------------------------------- notes

fn valid_id(id: &str) -> Result<(), Response> {
    if crate::vault::is_safe_name(id) {
        Ok(())
    } else {
        Err(error(
            StatusCode::NOT_FOUND,
            "not_found",
            "That note doesn't exist.",
        ))
    }
}

async fn notes_list(State(state): State<Arc<AppState>>) -> Response {
    match blocking(&state, |s| notes::list(&s.vault)).await {
        Err(r) => r,
        Ok(Ok(list)) => Json(json!({ "notes": list })).into_response(),
        Ok(Err(e)) => notes_error(e),
    }
}

async fn notes_get(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    if let Err(r) = valid_id(&id) {
        return r;
    }
    match blocking(&state, move |s| notes::get(&s.vault, &id)).await {
        Err(r) => r,
        Ok(Ok(n)) => Json(n).into_response(),
        Ok(Err(e)) => notes_error(e),
    }
}

async fn notes_create(
    State(state): State<Arc<AppState>>,
    Json(input): Json<NoteInput>,
) -> Response {
    match blocking(&state, move |s| notes::create(&s.vault, input)).await {
        Err(r) => r,
        Ok(Ok(n)) => (StatusCode::CREATED, Json(n)).into_response(),
        Ok(Err(e)) => notes_error(e),
    }
}

async fn notes_update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(input): Json<NoteInput>,
) -> Response {
    if let Err(r) = valid_id(&id) {
        return r;
    }
    match blocking(&state, move |s| notes::update(&s.vault, &id, input)).await {
        Err(r) => r,
        Ok(Ok(n)) => Json(n).into_response(),
        Ok(Err(e)) => notes_error(e),
    }
}

async fn notes_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    if let Err(r) = valid_id(&id) {
        return r;
    }
    match blocking(&state, move |s| notes::delete(&s.vault, &id)).await {
        Err(r) => r,
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => notes_error(e),
    }
}

#[derive(Deserialize)]
struct MarkdownIn {
    text: String,
}

async fn markdown(Json(body): Json<MarkdownIn>) -> Response {
    if body.text.len() > notes::MAX_BODY_BYTES {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid",
            "Too much text to preview.",
        );
    }
    Json(json!({ "html": notes::render_markdown(&body.text) })).into_response()
}

// ---------------------------------------------------------------------------- network

async fn network(State(state): State<Arc<AppState>>) -> Response {
    helper::call(&state.helper_socket, &HelperRequest::NetworkStatus)
        .await
        .into_response()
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

#[derive(Deserialize)]
struct WifiConnectIn {
    ssid: String,
    #[serde(default)]
    passphrase: Option<String>,
}

async fn wifi_connect(
    State(state): State<Arc<AppState>>,
    Json(body): Json<WifiConnectIn>,
) -> Response {
    let req = HelperRequest::WifiConnect {
        ssid: body.ssid,
        passphrase: body.passphrase.filter(|p| !p.is_empty()),
    };
    // Check here too, so a typo gets a clear answer without a round trip.
    if let Err(msg) = req.validate() {
        return error(StatusCode::BAD_REQUEST, "invalid", msg);
    }
    helper::call(&state.helper_socket, &req)
        .await
        .into_response()
}

async fn tailscale(State(state): State<Arc<AppState>>) -> Response {
    helper::call(&state.helper_socket, &HelperRequest::TailscaleStatus)
        .await
        .into_response()
}

// ---------------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::{KdfParams, Vault};
    use axum::body::Body;
    use http_body_util::BodyExt;
    use std::time::Duration;
    use tower::ServiceExt;

    fn app(require: bool) -> (tempfile::TempDir, Router) {
        app_with(require, "/nonexistent/helper.sock".into(), false)
    }

    fn app_with(
        require: bool,
        helper_socket: std::path::PathBuf,
        setup_any_address: bool,
    ) -> (tempfile::TempDir, Router) {
        let tmp = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState {
            helper_socket,
            logout_url: Some("https://auth.example/logout".into()),
            require_remote_user: require,
            setup_any_address,
            vault: Vault::new(
                tmp.path().join("vault"),
                KdfParams {
                    memory_kib: 1024,
                    iterations: 1,
                    parallelism: 1,
                },
                Duration::from_secs(600),
            ),
            hostlink: sidecar_hostlink::HostLink::new(
                sidecar_hostlink::TransferStore::new(tmp.path().join("transfer"), 1_000, 10_000),
                sidecar_hostlink::LinkSources::for_interface("usb-test"),
            ),
        });
        (tmp, router(state))
    }

    async fn send(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<serde_json::Value>,
        same_origin: bool,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("Remote-User", "karl");
        if same_origin {
            req = req.header("Sec-Fetch-Site", "same-origin");
        }
        let req = match body {
            Some(b) => req
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, v)
    }

    #[tokio::test]
    async fn requires_signed_in_user() {
        let (_t, app) = app(true);
        for uri in ["/", "/api/me", "/assets/app.js", "/api/notes"] {
            let req = axum::http::Request::builder()
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
        let req = axum::http::Request::builder()
            .uri("/healthz")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn security_headers_present() {
        let (_t, app) = app(true);
        let req = axum::http::Request::builder()
            .uri("/")
            .header("Remote-User", "karl")
            .body(Body::empty())
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        let csp = res.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("script-src 'self'") && !csp.contains("unsafe-inline"));
        assert_eq!(res.headers()["x-frame-options"], "DENY");
    }

    #[tokio::test]
    async fn me_reports_user() {
        let (_t, app) = app(true);
        let (s, v) = send(&app, "GET", "/api/me", None, false).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["user"], "karl");
        assert_eq!(v["logout_url"], "https://auth.example/logout");
    }

    #[tokio::test]
    async fn cross_site_writes_are_refused() {
        let (_t, app) = app(true);
        let body = json!({ "passphrase": "correct horse battery" });
        let (s, _) = send(&app, "POST", "/api/vault/setup", Some(body), false).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (_, v) = send(&app, "GET", "/api/vault", None, false).await;
        assert_eq!(v["state"], "uninitialized");
    }

    /// A stand-in helper that knows only first-boot setup.
    fn fake_setup_helper(dir: &std::path::Path) -> std::path::PathBuf {
        use sidecar_proto::Response as R;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let path = dir.join("helper.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let mut users = false;
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let resp = match serde_json::from_str(line.trim()).unwrap() {
                    HelperRequest::SetupStatus => R::SetupStatus { users_exist: users },
                    HelperRequest::SetInitialUser { username, .. } => {
                        users = true;
                        R::InitialUserCreated { username }
                    }
                    other => R::Error {
                        message: format!("fake helper can't {other}"),
                    },
                };
                let mut out = serde_json::to_vec(&resp).unwrap();
                out.push(b'\n');
                reader.into_inner().write_all(&out).await.unwrap();
            }
        });
        path
    }

    #[tokio::test]
    async fn setup_creates_vault_from_account_password() {
        let sock_dir = tempfile::tempdir().unwrap();
        let sock = fake_setup_helper(sock_dir.path());
        let (_t, app) = app_with(true, sock, true);

        let (_, v) = send(&app, "GET", "/api/setup", None, false).await;
        assert_eq!(v["needed"], true);
        assert_eq!(v["vault_exists"], false);

        let body = json!({"username": "karl", "password": "correct horse battery"});
        let (s, v) = send(&app, "POST", "/api/setup", Some(body), true).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["vault"], "created");
        let rk = v["recovery_key"].as_str().unwrap().to_string();

        // The vault starts locked and asks for the account password.
        let (_, v) = send(&app, "GET", "/api/vault", None, false).await;
        assert_eq!(v["state"], "locked");
        assert_eq!(v["mode"], "account");
        assert_eq!(v["has_recovery_key"], true);
        let unlock = json!({"passphrase": "correct horse battery"});
        let (s, _) = send(&app, "POST", "/api/vault/unlock", Some(unlock), true).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = send(&app, "POST", "/api/vault/lock", None, true).await;
        assert_eq!(s, StatusCode::OK);

        // After a reset the owner picks a new password and opens the vault with the key.
        let bad = json!({"recovery_key": "AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA",
                         "new_passphrase": "a brand new password"});
        let (s, v) = send(&app, "POST", "/api/vault/recover", Some(bad), true).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(v["code"], "wrong_recovery_key");
        let good = json!({"recovery_key": rk, "new_passphrase": "a brand new password"});
        let (s, _) = send(&app, "POST", "/api/vault/recover", Some(good), true).await;
        assert_eq!(s, StatusCode::OK);
        let (s, v) = send(&app, "POST", "/api/vault/recovery-key", None, true).await;
        assert_eq!(s, StatusCode::OK);
        assert_ne!(v["recovery_key"].as_str().unwrap(), rk);

        // Setup can't run twice.
        let body = json!({"username": "eve", "password": "correct horse battery"});
        let (s, _) = send(&app, "POST", "/api/setup", Some(body), true).await;
        assert_eq!(s, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn setup_can_leave_the_vault_for_later() {
        let sock_dir = tempfile::tempdir().unwrap();
        let sock = fake_setup_helper(sock_dir.path());
        let (_t, app) = app_with(true, sock, true);
        let body = json!({"username": "karl", "password": "correct horse battery",
                          "vault": "separate"});
        let (s, v) = send(&app, "POST", "/api/setup", Some(body), true).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["vault"], "later");
        assert!(v.get("recovery_key").is_none());
        let (_, v) = send(&app, "GET", "/api/vault", None, false).await;
        assert_eq!(v["state"], "uninitialized");
    }

    #[tokio::test]
    async fn vault_and_notes_flow() {
        let (_t, app) = app(true);
        let (_, v) = send(&app, "GET", "/api/vault", None, false).await;
        assert_eq!(v["state"], "uninitialized");

        let (s, v) = send(
            &app,
            "POST",
            "/api/vault/setup",
            Some(json!({"passphrase": "short"})),
            true,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        let (s, _) = send(
            &app,
            "POST",
            "/api/vault/setup",
            Some(json!({"passphrase": "correct horse battery"})),
            true,
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        let (s, n) = send(
            &app,
            "POST",
            "/api/notes",
            Some(json!({"title": "Hello", "body": "# Hi"})),
            true,
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let id = n["id"].as_str().unwrap().to_string();

        let (s, v) = send(&app, "GET", "/api/notes", None, false).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["notes"][0]["title"], "Hello");

        let upd = json!({"title": "Hello", "body": "changed", "base_updated": n["updated"]});
        let (s, n2) = send(
            &app,
            "PUT",
            &format!("/api/notes/{id}"),
            Some(upd.clone()),
            true,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(n2["body"], "changed");
        let (s, v) = send(&app, "PUT", &format!("/api/notes/{id}"), Some(upd), true).await;
        assert_eq!(s, StatusCode::CONFLICT);
        assert_eq!(v["note"]["body"], "changed");

        let (s, _) = send(&app, "GET", "/api/notes/..%2F..%2Fetc", None, false).await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        // Locking hides the notes.
        let (s, _) = send(&app, "POST", "/api/vault/lock", None, true).await;
        assert_eq!(s, StatusCode::OK);
        let (s, v) = send(&app, "GET", "/api/notes", None, false).await;
        assert_eq!(s, StatusCode::LOCKED);
        assert_eq!(v["code"], "vault_locked");

        let (s, v) = send(
            &app,
            "POST",
            "/api/vault/unlock",
            Some(json!({"passphrase": "nope nope nope"})),
            true,
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(v["code"], "wrong_passphrase");
        let (s, _) = send(
            &app,
            "POST",
            "/api/vault/unlock",
            Some(json!({"passphrase": "correct horse battery"})),
            true,
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        let (s, _) = send(&app, "DELETE", &format!("/api/notes/{id}"), None, true).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _) = send(&app, "GET", &format!("/api/notes/{id}"), None, false).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn markdown_preview_is_safe() {
        let (_t, app) = app(true);
        let (s, v) = send(
            &app,
            "POST",
            "/api/markdown",
            Some(json!({"text": "**hi** <img src=x onerror=alert(1)>"})),
            true,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let html = v["html"].as_str().unwrap();
        assert!(
            html.contains("<strong>hi</strong>") && !html.contains("<img"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn helper_down_is_503_and_bad_wifi_input_is_400() {
        let (_t, app) = app(true);
        let (s, v) = send(&app, "GET", "/api/wifi", None, false).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert!(v["error"].as_str().unwrap().contains("helper"));
        let (s, _) = send(
            &app,
            "POST",
            "/api/wifi/connect",
            Some(json!({"ssid": "Home", "passphrase": "short"})),
            true,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn host_page_needs_sign_in_and_same_origin_writes() {
        let (_tmp, app) = app(true);
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/host/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        let put = |same_origin: bool| {
            let mut b = axum::http::Request::builder()
                .method("PUT")
                .uri("/api/host/files/a.txt")
                .header("Remote-User", "karl");
            b = b.header(
                "Sec-Fetch-Site",
                if same_origin {
                    "same-origin"
                } else {
                    "cross-site"
                },
            );
            b.body(Body::from("hello")).unwrap()
        };
        let res = app.clone().oneshot(put(false)).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let res = app.clone().oneshot(put(true)).await.unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let res = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/host/")
                    .header("Remote-User", "karl")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let csp = res.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("media-src 'self' blob:"), "{csp}");
    }
}
