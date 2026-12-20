//! Shut down, restart, sleep and wake, from the dashboard.
//!
//! Every one of them locks the vault first: the key leaves memory before the Pi switches
//! off, and a sleeping Sidecar keeps nothing readable.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use sidecar_proto::Request as HelperRequest;

use crate::{helper, AppState};

/// `GET /api/power`: `{ "sleeping": bool }`.
pub async fn status(State(state): State<Arc<AppState>>) -> Response {
    helper::call(&state.helper_socket, &HelperRequest::PowerStatus)
        .await
        .into_response()
}

/// The helper action for `POST /api/power/{action}`.
pub fn request_for(action: &str) -> Option<HelperRequest> {
    Some(match action {
        "shutdown" => HelperRequest::PowerOff,
        "restart" => HelperRequest::Reboot,
        "sleep" => HelperRequest::Sleep,
        "wake" => HelperRequest::Wake,
        _ => return None,
    })
}

/// `POST /api/power/{shutdown|restart|sleep|wake}`.
pub async fn act(State(state): State<Arc<AppState>>, Path(action): Path<String>) -> Response {
    let Some(req) = request_for(&action) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "code": "unknown_action", "error": "Unknown power action." })),
        )
            .into_response();
    };
    if req != HelperRequest::Wake {
        state.vault.lock();
        tracing::info!(action, "vault locked before power action");
    }
    tracing::info!(action, "power action requested from the dashboard");
    helper::call(&state.helper_socket, &req)
        .await
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_actions() {
        assert_eq!(request_for("shutdown"), Some(HelperRequest::PowerOff));
        assert_eq!(request_for("restart"), Some(HelperRequest::Reboot));
        assert_eq!(request_for("sleep"), Some(HelperRequest::Sleep));
        assert_eq!(request_for("wake"), Some(HelperRequest::Wake));
        assert_eq!(request_for("poweroff; rm"), None);
    }
}
