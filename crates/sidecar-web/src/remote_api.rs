//! HTTP API for Remote (`/api/remote/*`). Signed-in only; everything but the WebSockets
//! needs the vault unlocked (423 `vault_locked` otherwise).
//!
//! | Method and path | Does |
//! | :-- | :-- |
//! | `GET /api/remote` | connections, keys (public halves), trusted servers, desktop support |
//! | `POST /api/remote/connections` | saves a connection |
//! | `PUT /api/remote/connections/{id}` | changes one (a missing password keeps the saved one) |
//! | `DELETE /api/remote/connections/{id}` | forgets one |
//! | `POST /api/remote/keys` | `{name}` makes a new Ed25519 key on the Sidecar |
//! | `POST /api/remote/keys/import` | `{name, private_key, passphrase}` imports one |
//! | `DELETE /api/remote/keys/{id}` | deletes a key no connection uses |
//! | `DELETE /api/remote/known-hosts/{id}` | forgets a trusted server key |
//! | `POST /api/remote/sessions` | `{id}` or `{quick}`, plus `password` and the view size: a ticket |
//! | `GET /api/remote/ssh?ticket=` | WebSocket: the SSH session ([`crate::ssh`]) |
//! | `GET /api/remote/desktop?ticket=` | WebSocket: RDP or VNC through guacd ([`crate::guac`]) |
//!
//! WebSockets are GET requests, which the CSRF middleware lets through, so both check the
//! origin themselves: another site must not be able to open a session with the cookie.

use std::sync::Arc;

use axum::extract::ws::{rejection::WebSocketUpgradeRejection, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use crate::remote::{
    self, Auth, ConnectionInput, ConnectionView, Kind, RemoteError, SshKeyView, Ticket, ViewSize,
};
use crate::security::is_same_origin;
use crate::vault::{is_safe_name, VaultError};
use crate::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/remote", get(overview))
        .route("/api/remote/connections", post(create))
        .route("/api/remote/connections/{id}", put(update).delete(remove))
        .route("/api/remote/keys", post(generate_key))
        .route("/api/remote/keys/import", post(import_key))
        .route("/api/remote/keys/{id}", delete(delete_key))
        .route("/api/remote/known-hosts/{id}", delete(forget_host))
        .route("/api/remote/sessions", post(new_session))
        .route("/api/remote/ssh", get(ssh_socket))
        .route("/api/remote/desktop", get(desktop_socket))
}

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": message.into(), "code": code })),
    )
        .into_response()
}

impl IntoResponse for RemoteError {
    fn into_response(self) -> Response {
        let msg = self.to_string();
        match self {
            RemoteError::Vault(VaultError::Locked) => {
                error(StatusCode::LOCKED, "vault_locked", msg)
            }
            RemoteError::Vault(VaultError::Other(e)) => {
                tracing::error!("remote: {e:#}");
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "Something went wrong on the Sidecar. The details are in its log.",
                )
            }
            RemoteError::NotFound => error(StatusCode::NOT_FOUND, "not_found", msg),
            RemoteError::Invalid(_) => error(StatusCode::BAD_REQUEST, "invalid", msg),
        }
    }
}

async fn blocking<T: Send + 'static>(
    state: &Arc<AppState>,
    f: impl FnOnce(&AppState) -> remote::Result<T> + Send + 'static,
) -> Result<T, Response> {
    let state = state.clone();
    match tokio::task::spawn_blocking(move || f(&state)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.into_response()),
        Err(e) => Err(RemoteError::Vault(VaultError::Other(e.into())).into_response()),
    }
}

fn check_id(id: &str) -> Result<(), Response> {
    if is_safe_name(id) {
        Ok(())
    } else {
        Err(RemoteError::NotFound.into_response())
    }
}

async fn overview(State(state): State<Arc<AppState>>) -> Response {
    let desktop = crate::guac::available().await;
    let open = state.sessions.open_count();
    match blocking(&state, |s| {
        let mut conns = remote::connections(&s.vault)?;
        // Most recently used first, then by name.
        conns.sort_by(|a, b| {
            b.last_used
                .cmp(&a.last_used)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let conns: Vec<ConnectionView> = conns.iter().map(ConnectionView::from).collect();
        let keys: Vec<SshKeyView> = remote::keys(&s.vault)?
            .iter()
            .map(SshKeyView::from)
            .collect();
        let hosts = remote::known_hosts(&s.vault)?;
        Ok(json!({
            "connections": conns,
            "keys": keys,
            "known_hosts": hosts,
        }))
    })
    .await
    {
        Ok(mut v) => {
            v["desktop_available"] = json!(desktop);
            v["open_sessions"] = json!(open);
            v["max_sessions"] = json!(remote::MAX_SESSIONS);
            Json(v).into_response()
        }
        Err(r) => r,
    }
}

async fn create(
    State(state): State<Arc<AppState>>,
    Json(input): Json<ConnectionInput>,
) -> Response {
    match blocking(&state, move |s| remote::create_connection(&s.vault, &input)).await {
        Ok(c) => (StatusCode::CREATED, Json(ConnectionView::from(&c))).into_response(),
        Err(r) => r,
    }
}

async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(input): Json<ConnectionInput>,
) -> Response {
    if let Err(r) = check_id(&id) {
        return r;
    }
    match blocking(&state, move |s| {
        remote::update_connection(&s.vault, &id, &input)
    })
    .await
    {
        Ok(c) => Json(ConnectionView::from(&c)).into_response(),
        Err(r) => r,
    }
}

async fn remove(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    if let Err(r) = check_id(&id) {
        return r;
    }
    match blocking(&state, move |s| remote::delete_connection(&s.vault, &id)).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct KeyName {
    #[serde(default)]
    name: String,
}

async fn generate_key(State(state): State<Arc<AppState>>, Json(b): Json<KeyName>) -> Response {
    match blocking(&state, move |s| remote::generate_key(&s.vault, &b.name)).await {
        Ok(k) => (StatusCode::CREATED, Json(SshKeyView::from(&k))).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct KeyImport {
    #[serde(default)]
    name: String,
    private_key: String,
    #[serde(default)]
    passphrase: String,
}

async fn import_key(State(state): State<Arc<AppState>>, Json(b): Json<KeyImport>) -> Response {
    let b = Zeroizing::new((b.name, b.private_key, b.passphrase));
    match blocking(&state, move |s| {
        remote::import_key(&s.vault, &b.0, &b.1, &b.2)
    })
    .await
    {
        Ok(k) => (StatusCode::CREATED, Json(SshKeyView::from(&k))).into_response(),
        Err(r) => r,
    }
}

async fn delete_key(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    if let Err(r) = check_id(&id) {
        return r;
    }
    match blocking(&state, move |s| remote::delete_key(&s.vault, &id)).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(r) => r,
    }
}

async fn forget_host(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    if let Err(r) = check_id(&id) {
        return r;
    }
    match blocking(&state, move |s| remote::forget_host(&s.vault, &id)).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct SessionRequest {
    /// A saved connection.
    id: Option<String>,
    /// Or one typed in for this time only.
    quick: Option<ConnectionInput>,
    /// For "ask each time" (or a quick connection).
    #[serde(default)]
    password: Option<String>,
    #[serde(flatten)]
    view: ViewSize,
}

async fn new_session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SessionRequest>,
) -> Response {
    if let Some(id) = &req.id {
        if let Err(r) = check_id(id) {
            return r;
        }
    }
    if state.sessions.open_count() >= remote::MAX_SESSIONS {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_sessions",
            format!(
                "{} sessions are already open. Close one first: the Sidecar keeps it to that many.",
                remote::MAX_SESSIONS
            ),
        );
    }
    let typed = req.password.map(Zeroizing::new);
    if let Some(p) = &typed {
        if let Err(e) = remote::check_password(p) {
            return e.into_response();
        }
    }
    let ticket = blocking(&state, move |s| {
        let (conn_id, input, saved_password) = match (req.id, req.quick) {
            (Some(id), _) => {
                let c = remote::get_connection(&s.vault, &id)?;
                let input = ConnectionInput {
                    name: c.name.clone(),
                    kind: c.kind,
                    host: c.host.clone(),
                    port: Some(c.port),
                    username: c.username.clone(),
                    auth: c.auth,
                    key_id: c.key_id.clone(),
                    password: None,
                    domain: c.domain.clone(),
                    security: c.security,
                    ignore_cert: c.ignore_cert,
                };
                (Some(id), input, c.password.map(Zeroizing::new))
            }
            (None, Some(q)) => {
                let keys = remote::keys(&s.vault)?;
                (None, remote::normalize(&q, &keys)?, None)
            }
            (None, None) => {
                return Err(RemoteError::Invalid("Choose a connection.".into()));
            }
        };
        let key = match (input.auth, &input.key_id) {
            (Auth::Key, Some(k)) => Some(remote::private_key(&s.vault, k)?),
            _ => None,
        };
        let password = match input.auth {
            Auth::Password => saved_password.or(typed),
            Auth::Ask => typed,
            Auth::Key | Auth::None => None,
        };
        // Desktops can't ask halfway through, so a password must be here already.
        if input.kind != Kind::Ssh && input.auth == Auth::Ask && password.is_none() {
            return Err(RemoteError::Invalid("Enter the password.".into()));
        }
        Ok(Ticket::new(conn_id, &input, password, key, &req.view))
    })
    .await;
    let ticket = match ticket {
        Ok(t) => t,
        Err(r) => return r,
    };
    let kind = ticket.kind;
    match state.sessions.issue(ticket) {
        Ok(id) => Json(json!({ "ticket": id, "kind": kind })).into_response(),
        Err(e) => error(StatusCode::TOO_MANY_REQUESTS, "busy", e.to_string()),
    }
}

#[derive(Deserialize)]
struct TicketQuery {
    ticket: String,
}

fn refuse_cross_site(headers: &HeaderMap) -> Option<Response> {
    (!is_same_origin(headers)).then(|| {
        error(
            StatusCode::FORBIDDEN,
            "cross_site",
            "cross-site request refused",
        )
    })
}

async fn ssh_socket(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TicketQuery>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Some(r) = refuse_cross_site(&headers) {
        return r;
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(e) => return e.into_response(),
    };
    let Some(ticket) = state.sessions.take(&q.ticket, &[Kind::Ssh]) else {
        return error(
            StatusCode::NOT_FOUND,
            "no_ticket",
            "That session expired. Connect again.",
        );
    };
    ws.max_message_size(1024 * 1024)
        .on_upgrade(move |socket| async move {
            let Some(_slot) = state.sessions.try_open() else {
                return;
            };
            crate::ssh::run(state.clone(), ticket, socket).await;
        })
}

#[derive(Deserialize)]
struct DesktopQuery {
    ticket: String,
}

async fn desktop_socket(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<DesktopQuery>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Some(r) = refuse_cross_site(&headers) {
        return r;
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(e) => return e.into_response(),
    };
    let Some(ticket) = state.sessions.take(&q.ticket, &[Kind::Rdp, Kind::Vnc]) else {
        return error(
            StatusCode::NOT_FOUND,
            "no_ticket",
            "That session expired. Connect again.",
        );
    };
    // guacamole-common-js asks for the "guacamole" subprotocol and gives up without it.
    ws.protocols(["guacamole"])
        .max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| async move {
            let Some(_slot) = state.sessions.try_open() else {
                return;
            };
            crate::guac::run(state.clone(), ticket, socket).await;
        })
}
