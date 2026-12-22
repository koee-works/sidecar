//! Software updates: what's installed, what's new, and starting an update.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use sidecar_proto::Request;

use crate::helper::{self, CallResult};
use crate::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/update", get(status))
        .route("/api/update/check", post(check))
        .route("/api/update/install", post(install))
        .route("/api/update/auto-check", put(auto_check))
}

/// `GET /api/update`: [`sidecar_proto::UpdateStatus`].
async fn status(State(state): State<Arc<AppState>>) -> Response {
    helper::call(&state.helper_socket, &Request::UpdateStatus)
        .await
        .into_response()
}

async fn check(State(state): State<Arc<AppState>>) -> Response {
    helper::call(&state.helper_socket, &Request::UpdateCheck)
        .await
        .into_response()
}

/// Installs the offered version, which ends in a restart. The vault locks first, as before
/// every restart.
async fn install(State(state): State<Arc<AppState>>) -> Response {
    let answer = helper::call(&state.helper_socket, &Request::UpdateInstall).await;
    if matches!(answer, CallResult::Ok(_)) {
        state.vault.lock();
        tracing::info!("vault locked: an update is being installed");
    }
    answer.into_response()
}

#[derive(Deserialize)]
struct AutoCheck {
    on: bool,
}

async fn auto_check(State(state): State<Arc<AppState>>, Json(body): Json<AutoCheck>) -> Response {
    helper::call(
        &state.helper_socket,
        &Request::UpdateAutoCheck { on: body.on },
    )
    .await
    .into_response()
}
