//! HTTP API for Files (`/api/files/*`). Signed-in only, and every call needs the vault
//! unlocked (423 `vault_locked` otherwise, like notes).
//!
//! | Method and path | Does |
//! | :-- | :-- |
//! | `GET /api/files?folder=ID` | list a folder (top level without `folder`) |
//! | `POST /api/files/folders` | `{parent, name, rename_if_taken}` makes a folder |
//! | `PUT /api/files/upload?parent=ID&name=NAME` | streams the body in as a new file |
//! | `GET /api/files/{id}/content[?inline=1]` | streams a file out |
//! | `PATCH /api/files/{id}` | `{name?, parent?}` renames or moves |
//! | `DELETE /api/files/{id}` | deletes a file, or a folder and its contents |
//! | `POST /api/files/from-transfer` | `{name, parent, remove}` encrypts a transfer-area file in |
//! | `POST /api/files/{id}/to-transfer` | decrypts a copy into the transfer area |
//!
//! The last two keep the bytes on the Sidecar instead of sending them through the browser.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sidecar_hostlink::transfer::{FileEntry, TransferError};

use crate::files::{Change, FilesError};
use crate::vault::{is_safe_name, VaultError};
use crate::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/files", get(list))
        .route("/api/files/folders", post(create_folder))
        .route("/api/files/upload", put(upload))
        .route("/api/files/from-transfer", post(from_transfer))
        .route("/api/files/{id}", patch(change).delete(delete))
        .route("/api/files/{id}/content", get(content))
        .route("/api/files/{id}/to-transfer", post(to_transfer))
}

pub(crate) fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": message.into(), "code": code })),
    )
        .into_response()
}

impl IntoResponse for FilesError {
    fn into_response(self) -> Response {
        let msg = self.to_string();
        match self {
            FilesError::Vault(VaultError::Locked) => error(StatusCode::LOCKED, "vault_locked", msg),
            FilesError::Vault(VaultError::Other(e)) => {
                tracing::error!("files: {e:#}");
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "Something went wrong on the Sidecar. The details are in its log.",
                )
            }
            FilesError::Io(e) => {
                tracing::error!("files: {e}");
                error(StatusCode::INTERNAL_SERVER_ERROR, "io", msg)
            }
            FilesError::NotFound => error(StatusCode::NOT_FOUND, "not_found", msg),
            FilesError::BadName(_) | FilesError::Invalid(_) | FilesError::Interrupted(_) => {
                error(StatusCode::BAD_REQUEST, "invalid", msg)
            }
            FilesError::Exists(_) => error(StatusCode::CONFLICT, "exists", msg),
            FilesError::TooLarge { .. } => error(StatusCode::PAYLOAD_TOO_LARGE, "too_large", msg),
        }
    }
}

/// Ids are the vault's random names; anything else can't exist.
fn check_id(id: &str) -> Result<(), Response> {
    if is_safe_name(id) {
        Ok(())
    } else {
        Err(FilesError::NotFound.into_response())
    }
}

fn check_folder(folder: &Option<String>) -> Result<(), Response> {
    match folder {
        Some(id) => check_id(id),
        None => Ok(()),
    }
}

/// Empty strings mean the top level, so `?folder=` works as well as leaving it out.
fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}

async fn blocking<T: Send + 'static>(
    state: &Arc<AppState>,
    f: impl FnOnce(&AppState) -> Result<T, FilesError> + Send + 'static,
) -> Result<T, Response> {
    let state = state.clone();
    match tokio::task::spawn_blocking(move || f(&state)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.into_response()),
        Err(e) => Err(FilesError::Vault(VaultError::Other(e.into())).into_response()),
    }
}

#[derive(Deserialize)]
struct ListQuery {
    folder: Option<String>,
}

async fn list(State(state): State<Arc<AppState>>, Query(q): Query<ListQuery>) -> Response {
    let folder = non_empty(q.folder);
    if let Err(r) = check_folder(&folder) {
        return r;
    }
    match blocking(&state, move |s| s.files.list(&s.vault, folder.as_deref())).await {
        Ok(l) => Json(l).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct NewFolder {
    parent: Option<String>,
    name: String,
    #[serde(default)]
    rename_if_taken: bool,
}

async fn create_folder(State(state): State<Arc<AppState>>, Json(b): Json<NewFolder>) -> Response {
    let parent = non_empty(b.parent);
    if let Err(r) = check_folder(&parent) {
        return r;
    }
    match blocking(&state, move |s| {
        s.files
            .create_folder(&s.vault, parent.as_deref(), &b.name, b.rename_if_taken)
    })
    .await
    {
        Ok(e) => (StatusCode::CREATED, Json(e)).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct UploadQuery {
    parent: Option<String>,
    name: String,
}

async fn upload(
    State(state): State<Arc<AppState>>,
    Query(q): Query<UploadQuery>,
    req: Request,
) -> Response {
    let parent = non_empty(q.parent);
    if let Err(r) = check_folder(&parent) {
        return r;
    }
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let body = req.into_body().into_data_stream();
    match state
        .files
        .upload(&state.vault, parent.as_deref(), &q.name, declared, body)
        .await
    {
        Ok(e) => (StatusCode::CREATED, Json(e)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// RFC 6266 / 5987 `filename*` value.
pub fn encode_filename(name: &str) -> String {
    let mut out = String::from("UTF-8''");
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Deserialize)]
struct ContentQuery {
    /// `?inline=1` or `?inline=true` asks to show the file in the browser if it's safe to.
    inline: Option<String>,
}

async fn content(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<ContentQuery>,
) -> Response {
    if let Err(r) = check_id(&id) {
        return r;
    }
    let (entry, stream) = match state.files.open(&state.vault, &id).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    file_response(&entry.name, entry.size, is_inline(&q.inline), stream)
}

/// `?inline=1` or `?inline=true`.
pub(crate) fn is_inline(q: &Option<String>) -> bool {
    matches!(q.as_deref(), Some("1" | "true"))
}

/// Sends a file. With `inline`, shows it in the browser if it's safe to: only types that can't
/// run script; everything else downloads, so a file can never act as a page on Sidecar's
/// origin.
pub(crate) fn file_response<S>(name: &str, size: u64, inline: bool, content: S) -> Response
where
    S: futures_util::TryStream + Send + 'static,
    S::Ok: Into<axum::body::Bytes>,
    S::Error: Into<axum::BoxError>,
{
    let inline = inline
        .then(|| sidecar_hostlink::transfer::inline_type(name))
        .flatten();
    let disposition = format!(
        "{}; filename*={}",
        if inline.is_some() {
            "inline"
        } else {
            "attachment"
        },
        encode_filename(name)
    );
    let mut res = Body::from_stream(content).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(inline.unwrap_or("application/octet-stream")),
    );
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    res
}

async fn change(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(mut c): Json<Change>,
) -> Response {
    if let Err(r) = check_id(&id) {
        return r;
    }
    if let Some(p) = c.parent.take() {
        let p = non_empty(p);
        if let Err(r) = check_folder(&p) {
            return r;
        }
        c.parent = Some(p);
    }
    match blocking(&state, move |s| s.files.change(&s.vault, &id, c)).await {
        Ok(e) => Json(e).into_response(),
        Err(r) => r,
    }
}

async fn delete(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    if let Err(r) = check_id(&id) {
        return r;
    }
    match blocking(&state, move |s| s.files.delete(&s.vault, &id)).await {
        Ok(n) => Json(json!({ "deleted": n })).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct FromTransfer {
    name: String,
    parent: Option<String>,
    /// Delete the plaintext original once the encrypted copy is saved.
    #[serde(default)]
    remove: bool,
}

async fn from_transfer(
    State(state): State<Arc<AppState>>,
    Json(b): Json<FromTransfer>,
) -> Response {
    let parent = non_empty(b.parent);
    if let Err(r) = check_folder(&parent) {
        return r;
    }
    let store = &state.hostlink.store;
    let path = match store.path_of(&b.name).await {
        Ok(p) => p,
        Err(e) => return error(StatusCode::NOT_FOUND, "not_found", e.to_string()),
    };
    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) => return FilesError::Io(e).into_response(),
    };
    let len = file.metadata().await.map(|m| m.len()).ok();
    let body = tokio_util::io::ReaderStream::new(file);
    let entry = match state
        .files
        .upload(&state.vault, parent.as_deref(), &b.name, len, body)
        .await
    {
        Ok(e) => e,
        Err(e) => return e.into_response(),
    };
    if b.remove && store.delete(&b.name).await.is_ok() {
        state
            .hostlink
            .shelf
            .notify(sidecar_hostlink::HostEvent::FilesChanged);
    }
    (StatusCode::CREATED, Json(entry)).into_response()
}

async fn to_transfer(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    if let Err(r) = check_id(&id) {
        return r;
    }
    let (entry, stream) = match state.files.open(&state.vault, &id).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let stream = Box::pin(stream);
    let saved = state
        .hostlink
        .store
        .put(&entry.name, Some(entry.size), stream)
        .await;
    saved_to_transfer(&state, saved)
}

/// Answers for a copy into the transfer area, and tells open pages about it.
pub(crate) fn saved_to_transfer(
    state: &AppState,
    saved: Result<FileEntry, TransferError>,
) -> Response {
    match saved {
        Ok(saved) => {
            state
                .hostlink
                .shelf
                .notify(sidecar_hostlink::HostEvent::FilesChanged);
            (StatusCode::CREATED, Json(saved)).into_response()
        }
        Err(e) => {
            let status = match e {
                TransferError::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
                TransferError::BadName(_) => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            error(status, "transfer", e.to_string())
        }
    }
}
