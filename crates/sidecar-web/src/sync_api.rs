//! HTTP API for sync (docs/sync.md). Signed-in only, and only with the vault unlocked (423
//! `vault_locked` otherwise): what syncs with what is as private as the files.
//!
//! | Method and path | Does |
//! | :-- | :-- |
//! | `GET /api/sync` | whether sync is on, and each connection's state |
//! | `POST /api/sync` | one `SyncRequest` (crates/sidecar-addons/src/sync.rs), such as `{"do": "sync_now", "id": "c1"}` |
//!
//! The files themselves go through `/api/addons/sync/folders/{connection}` (addons_api.rs).

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use sidecar_addons::proto::{Request as ManagerRequest, Response as ManagerResponse};
use sidecar_addons::sync::SyncRequest;

use crate::addons::CallError;
use crate::addons_api::{error, unlocked};
use crate::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/sync", get(status).post(act))
}

async fn status(State(state): State<Arc<AppState>>) -> Response {
    // The page asks every few seconds. That isn't using the vault, so it may still lock.
    if !state.vault.is_unlocked() {
        return error(StatusCode::LOCKED, "vault_locked", "The vault is locked.");
    }
    call(&state, SyncRequest::Status).await
}

async fn act(State(state): State<Arc<AppState>>, Json(sync): Json<SyncRequest>) -> Response {
    if let Err(r) = unlocked(&state) {
        return r;
    }
    call(&state, sync).await
}

async fn call(state: &AppState, sync: SyncRequest) -> Response {
    match state.addons.call(&ManagerRequest::Sync { sync }).await {
        Ok(ManagerResponse::Sync { sync }) => Json(sync).into_response(),
        Ok(ManagerResponse::Done) => Json(json!({ "is": "done" })).into_response(),
        Ok(_) => CallError::Unavailable("unexpected answer".into()).into_response(),
        Err(CallError::Refused(m)) => error(StatusCode::BAD_REQUEST, "refused", sentence(&m)),
        Err(e) => e.into_response(),
    }
}

/// The manager's reasons start in lower case, for its log.
fn sentence(m: &str) -> String {
    let mut c = m.chars();
    let mut s: String = c.next().into_iter().flat_map(char::to_uppercase).collect();
    s.push_str(c.as_str());
    if !s.ends_with(['.', '?', '!']) {
        s.push('.');
    }
    s
}
