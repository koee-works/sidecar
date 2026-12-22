//! Client for `sidecar-helper`'s Unix socket.

use std::path::Path;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use sidecar_proto::{Request, Response as HelperResponse};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Long enough to join a Wi-Fi network (the helper waits up to 30 s for that).
const TIMEOUT: Duration = Duration::from_secs(40);

pub enum CallResult {
    Ok(HelperResponse),
    /// The helper answered with an error of its own.
    ActionFailed(String),
    /// The helper could not be reached or answered nonsense.
    Unavailable(String),
}

pub async fn call(socket: &Path, req: &Request) -> CallResult {
    match tokio::time::timeout(TIMEOUT, exchange(socket, req)).await {
        Err(_) => CallResult::Unavailable("the helper did not answer in time".into()),
        Ok(Err(e)) => CallResult::Unavailable(format!("could not reach the helper: {e}")),
        Ok(Ok(HelperResponse::Error { message })) => CallResult::ActionFailed(message),
        Ok(Ok(resp)) => CallResult::Ok(resp),
    }
}

async fn exchange(socket: &Path, req: &Request) -> std::io::Result<HelperResponse> {
    let mut stream = UnixStream::connect(socket).await?;
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    let mut reader = BufReader::new(stream);
    let mut answer = String::new();
    reader.read_line(&mut answer).await?;
    Ok(serde_json::from_str(answer.trim())?)
}

impl IntoResponse for CallResult {
    fn into_response(self) -> Response {
        match self {
            CallResult::Ok(HelperResponse::WifiList { networks }) => {
                Json(json!({ "networks": networks })).into_response()
            }
            CallResult::Ok(HelperResponse::WifiRadio(r)) => Json(json!({
                "enabled": r.enabled,
                "country": r.country,
                "needs_country": r.needs_country(),
                "countries": sidecar_proto::WIFI_COUNTRIES,
            }))
            .into_response(),
            CallResult::Ok(HelperResponse::TailscaleStatus(s)) => Json(s).into_response(),
            CallResult::Ok(HelperResponse::NetworkStatus(s)) => Json(s).into_response(),
            CallResult::Ok(HelperResponse::ChangePending(p)) => Json(p).into_response(),
            CallResult::Ok(HelperResponse::ChangeConfirmed { id }) => {
                Json(json!({ "confirmed": id })).into_response()
            }
            CallResult::Ok(HelperResponse::ChangeRolledBack { id }) => {
                Json(json!({ "rolled_back": id })).into_response()
            }
            CallResult::Ok(HelperResponse::TailscaleLogin {
                backend_state,
                auth_url,
            }) => Json(json!({ "backend_state": backend_state, "auth_url": auth_url }))
                .into_response(),
            CallResult::Ok(HelperResponse::NetbirdLogin {
                status,
                auth_url,
                user_code,
            }) => Json(json!({ "status": status, "auth_url": auth_url, "user_code": user_code }))
                .into_response(),
            CallResult::Ok(HelperResponse::Done) => Json(json!({ "ok": true })).into_response(),
            CallResult::Ok(HelperResponse::SetupStatus { users_exist }) => {
                Json(json!({ "users_exist": users_exist })).into_response()
            }
            CallResult::Ok(HelperResponse::InitialUserCreated { username }) => {
                Json(json!({ "username": username })).into_response()
            }
            CallResult::Ok(HelperResponse::SignInSessionsEnded) => {
                Json(json!({ "sessions_ended": true })).into_response()
            }
            CallResult::Ok(HelperResponse::ClockFromHost { changed }) => {
                Json(json!({ "changed": changed })).into_response()
            }
            CallResult::Ok(HelperResponse::PowerStatus { sleeping }) => {
                Json(json!({ "sleeping": sleeping })).into_response()
            }
            CallResult::Ok(HelperResponse::UpdateStatus(s)) => Json(s).into_response(),
            CallResult::Ok(HelperResponse::RescueReply(r)) => Json(r).into_response(),
            CallResult::Ok(HelperResponse::RescueStatus(s)) => Json(s).into_response(),
            CallResult::Ok(HelperResponse::PortalSignIn(p)) => Json(p).into_response(),
            CallResult::Ok(HelperResponse::UsbDrives { drives }) => {
                Json(json!({ "drives": drives })).into_response()
            }
            CallResult::Ok(HelperResponse::Error { message })
            | CallResult::ActionFailed(message) => {
                (StatusCode::BAD_GATEWAY, Json(json!({ "error": message }))).into_response()
            }
            CallResult::Unavailable(message) => {
                tracing::warn!("{message}");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": message })),
                )
                    .into_response()
            }
        }
    }
}
