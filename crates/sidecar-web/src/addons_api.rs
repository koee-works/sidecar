//! HTTP API for add-ons (`/api/addons/*`). Signed-in only. Everything but the list needs the
//! vault unlocked (423 `vault_locked` otherwise): add-on data is encrypted with it.
//!
//! | Method and path | Does |
//! | :-- | :-- |
//! | `GET /api/addons` | the catalog with each add-on's state, page address and settings |
//! | `POST /api/addons/{id}/install` | downloads and starts it (answers at once) |
//! | `POST /api/addon-file/review` | `{file}`: what an add-on file asks for. Changes nothing |
//! | `POST /api/addon-file/install` | `{file}`: installs it, or updates the one it replaces |
//! | `DELETE /api/addons/{id}[?data=1]` | removes it, with `data=1` also what it stored |
//! | `PUT /api/addons/{id}/options` | `{settings?, keep_running?}` |
//! | `GET /api/addons/{id}/folders/{name}?path=A/B` | lists one of its folders |
//! | `DELETE ...?path=A/B` | deletes a file, or a folder and its contents |
//! | `GET .../content?path=A/B[&inline=1]` | streams a file out |
//! | `PUT .../upload?path=A&name=N` | streams the body in as a new file |
//! | `POST .../mkdir` | `{path, name, rename_if_taken}` |
//! | `POST .../copy-in` | `{from: "vault"\|"transfer", item, path}` |
//! | `POST .../copy-out` | `{to: "vault"\|"transfer", path, parent?}` |
//!
//! The folders inside Synced (docs/sync.md) are reached the same way, with `sync` as the id.
//! The two copies keep the bytes on the Sidecar instead of sending them through the browser.

use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use nix::fcntl::{openat2, OFlag, OpenHow, ResolveFlag};
use serde::Deserialize;
use serde_json::json;
use sidecar_addons::manifest::MAX_FILE_BYTES;
use sidecar_addons::proto::{Request as ManagerRequest, Response as ManagerResponse};
use sidecar_hostlink::transfer::{check_name, FileEntry, TransferError};
use sidecar_hostlink::{HostEvent, TransferStore};
use tokio_util::io::ReaderStream;

use crate::addons::CallError;
use crate::files::{disk_free, DISK_RESERVE_BYTES};
use crate::files_api::encode_filename;
use crate::vault::is_safe_name;
use crate::AppState;

const FOLDER: &str = "/api/addons/{id}/folders/{name}";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/addons", get(list))
        .route("/api/addons/{id}", axum::routing::delete(remove))
        .route("/api/addons/{id}/install", post(install))
        .route("/api/addon-file/review", post(review_file))
        .route("/api/addon-file/install", post(install_file))
        .route("/api/addons/{id}/options", put(options))
        .route(FOLDER, get(folder_list).delete(folder_delete))
        .route(&format!("{FOLDER}/content"), get(folder_content))
        .route(&format!("{FOLDER}/upload"), put(folder_upload))
        .route(&format!("{FOLDER}/mkdir"), post(folder_mkdir))
        .route(&format!("{FOLDER}/copy-in"), post(folder_copy_in))
        .route(&format!("{FOLDER}/copy-out"), post(folder_copy_out))
}

pub(crate) fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": message.into(), "code": code })),
    )
        .into_response()
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found", "That isn't there.")
}

pub(crate) fn unlocked(state: &AppState) -> Result<(), Response> {
    if state.vault.is_unlocked() {
        state.vault.touch();
        Ok(())
    } else {
        Err(error(
            StatusCode::LOCKED,
            "vault_locked",
            "The vault is locked.",
        ))
    }
}

impl IntoResponse for CallError {
    fn into_response(self) -> Response {
        match self {
            CallError::Refused(m) => error(StatusCode::BAD_REQUEST, "refused", m),
            CallError::Unavailable(e) => {
                tracing::warn!("add-on manager: {e}");
                error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "Sidecar's add-on manager isn't running.",
                )
            }
        }
    }
}

// ------------------------------------------------------------------- installing and settings

async fn list(State(state): State<Arc<AppState>>) -> Response {
    let overview = match state.addons.overview().await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let addons: Vec<_> = overview
        .addons
        .iter()
        .map(|a| {
            let mut v = serde_json::to_value(a).unwrap_or_default();
            v["url"] = json!(state.addons.page_url(&a.id));
            v
        })
        .collect();
    Json(json!({ "memory_limits": overview.memory_limits, "addons": addons })).into_response()
}

async fn manage(state: &AppState, req: ManagerRequest) -> Response {
    if let Err(r) = unlocked(state) {
        return r;
    }
    match state.addons.call(&req).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn install(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    manage(&state, ManagerRequest::Install { id }).await
}

#[derive(Deserialize)]
struct AddonFile {
    file: String,
}

fn too_big() -> Response {
    error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "too_large",
        "That file is too big to be an add-on.",
    )
}

async fn review_file(State(state): State<Arc<AppState>>, Json(b): Json<AddonFile>) -> Response {
    if let Err(r) = unlocked(&state) {
        return r;
    }
    if b.file.len() > MAX_FILE_BYTES {
        return too_big();
    }
    let req = ManagerRequest::ReviewFile { file: b.file };
    match state.addons.call(&req).await {
        Ok(ManagerResponse::Review(r)) => Json(r).into_response(),
        Ok(_) => CallError::Unavailable("unexpected answer".into()).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn install_file(State(state): State<Arc<AppState>>, Json(b): Json<AddonFile>) -> Response {
    if b.file.len() > MAX_FILE_BYTES {
        return too_big();
    }
    manage(&state, ManagerRequest::InstallFile { file: b.file }).await
}

#[derive(Deserialize)]
struct RemoveQuery {
    data: Option<String>,
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<RemoveQuery>,
) -> Response {
    let delete_data = q.data.as_deref() == Some("1");
    manage(&state, ManagerRequest::Remove { id, delete_data }).await
}

#[derive(Deserialize)]
struct Options {
    #[serde(default)]
    settings: BTreeMap<String, String>,
    keep_running: Option<bool>,
}

async fn options(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(o): Json<Options>,
) -> Response {
    let req = ManagerRequest::SetOptions {
        id,
        settings: o.settings,
        keep_running: o.keep_running,
    };
    manage(&state, req).await
}

// ------------------------------------------------------------------------------- folders

/// A place below a folder of an add-on, or below Synced. The kernel resolves the path and
/// refuses links: the sync engine writes there too, and must not be able to point the web app
/// at its own files.
struct Place {
    /// Goes through the open folder, so it can't be swapped for a link afterwards.
    path: PathBuf,
    _dir: OwnedFd,
    /// For new files and folders. Whoever runs the add-on reads them; the sync engine
    /// also changes and deletes them.
    file_mode: u32,
    folder_mode: u32,
}

impl Place {
    fn open(root: &FsPath, below: &str, id: &str) -> std::io::Result<(Self, PathBuf)> {
        let root = std::fs::File::open(root)?;
        let how = OpenHow::new()
            .flags(OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC)
            .resolve(ResolveFlag::RESOLVE_BENEATH | ResolveFlag::RESOLVE_NO_SYMLINKS);
        let below = if below.is_empty() { "." } else { below };
        let dir = openat2(&root, below, how)?;
        let path = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        let shared = id == sidecar_addons::sync::ID;
        let place = Place {
            path: path.clone(),
            _dir: dir,
            file_mode: if shared { 0o660 } else { 0o644 },
            folder_mode: if shared { 0o2770 } else { 0o755 },
        };
        Ok((place, path))
    }
}

fn root_and_parts<'a>(
    state: &AppState,
    id: &str,
    name: &str,
    path: &'a str,
) -> Result<(PathBuf, Vec<&'a str>), Response> {
    unlocked(state)?;
    let root = state.addons.folder(id, name).ok_or_else(not_found)?;
    if !root.is_dir() {
        return Err(error(
            StatusCode::CONFLICT,
            "not_ready",
            "That add-on isn't ready yet. Try again in a moment.",
        ));
    }
    let parts = path
        .split('/')
        .filter(|p| !p.is_empty())
        .map(|p| check_name(p).map_err(transfer_error))
        .collect::<Result<_, _>>()?;
    Ok((root, parts))
}

/// A folder to list or to put something in.
fn locate_folder(state: &AppState, id: &str, name: &str, path: &str) -> Result<Place, Response> {
    let (root, parts) = root_and_parts(state, id, name, path)?;
    Ok(Place::open(&root, &parts.join("/"), id)
        .map_err(io_error)?
        .0)
}

/// A file or folder inside. Not the add-on's folder itself: the add-on needs it.
fn locate_item(
    state: &AppState,
    id: &str,
    name: &str,
    path: &str,
) -> Result<(Place, String), Response> {
    let (root, parts) = root_and_parts(state, id, name, path)?;
    let (item, folder) = parts.split_last().ok_or_else(not_found)?;
    let (mut place, dir) = Place::open(&root, &folder.join("/"), id).map_err(io_error)?;
    place.path = dir.join(item);
    Ok((place, item.to_string()))
}

fn transfer_error(e: TransferError) -> Response {
    let message = e.to_string();
    match e {
        TransferError::BadName(_) | TransferError::Interrupted(_) => {
            error(StatusCode::BAD_REQUEST, "invalid", message)
        }
        TransferError::TooLarge { .. } => {
            error(StatusCode::PAYLOAD_TOO_LARGE, "too_large", message)
        }
        TransferError::NotFound => not_found(),
        TransferError::Io(e) => io_error(e),
    }
}

fn io_error(e: std::io::Error) -> Response {
    match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => not_found(),
        std::io::ErrorKind::AlreadyExists => error(
            StatusCode::CONFLICT,
            "exists",
            "There's already something with that name.",
        ),
        _ => {
            tracing::error!("add-on folder: {e}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "io",
                format!("Sidecar couldn't do that: {e}"),
            )
        }
    }
}

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
    inline: Option<String>,
}

type Folder = Path<(String, String)>;

async fn folder_list(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Folder,
    Query(q): Query<PathQuery>,
) -> Response {
    let dir = match locate_folder(&state, &id, &name, &q.path) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let listed =
        tokio::task::spawn_blocking(move || read_folder(&dir.path).map(|e| (e, free(&dir.path))));
    match listed.await {
        Ok(Ok((entries, free))) => {
            Json(json!({ "entries": entries, "free_bytes": free })).into_response()
        }
        Ok(Err(e)) => io_error(e),
        Err(e) => io_error(std::io::Error::other(e)),
    }
}

fn free(dir: &FsPath) -> Option<u64> {
    disk_free(dir).map(|f| f.saturating_sub(DISK_RESERVE_BYTES))
}

/// Folders first, then by name. Hidden files (unfinished uploads) and links are left out.
fn read_folder(dir: &FsPath) -> std::io::Result<Vec<serde_json::Value>> {
    let mut found = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let meta = e.metadata()?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !(meta.is_dir() || meta.is_file()) {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        found.push((!meta.is_dir(), name, meta.len(), modified));
    }
    found.sort_by_cached_key(|(file, name, ..)| (*file, name.to_lowercase()));
    Ok(found
        .into_iter()
        .map(|(file, name, size, modified)| {
            json!({
                "name": name,
                "kind": if file { "file" } else { "folder" },
                "size": file.then_some(size),
                "modified": modified,
            })
        })
        .collect())
}

async fn folder_delete(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Folder,
    Query(q): Query<PathQuery>,
) -> Response {
    let (item, _) = match locate_item(&state, &id, &name, &q.path) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let removed = async {
        if tokio::fs::symlink_metadata(&item.path).await?.is_dir() {
            tokio::fs::remove_dir_all(&item.path).await
        } else {
            tokio::fs::remove_file(&item.path).await
        }
    }
    .await;
    match removed {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => io_error(e),
    }
}

fn never_links() -> i32 {
    (OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits()
}

/// Opens a regular file for reading, with its size. Never through a link.
async fn open(path: &FsPath) -> Result<(tokio::fs::File, u64), Response> {
    // NONBLOCK: a pipe planted there would otherwise wait for someone to write to it.
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(never_links())
        .open(path)
        .await
        .map_err(io_error)?;
    let meta = file.metadata().await.map_err(io_error)?;
    if !meta.is_file() {
        return Err(not_found());
    }
    Ok((file, meta.len()))
}

/// Ends the stream when the vault locks: an open file would keep the add-on's folder open.
/// Until then, copying counts as using the vault.
fn while_unlocked<B, E: std::fmt::Display>(
    state: Arc<AppState>,
    stream: impl Stream<Item = Result<B, E>>,
) -> impl Stream<Item = Result<B, std::io::Error>> {
    stream.map(move |chunk| {
        if !state.vault.is_unlocked() {
            return Err(std::io::Error::other("the vault locked"));
        }
        state.vault.touch();
        chunk.map_err(|e| std::io::Error::other(e.to_string()))
    })
}

async fn folder_content(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Folder,
    Query(q): Query<PathQuery>,
) -> Response {
    let (item, file_name) = match locate_item(&state, &id, &name, &q.path) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let (file, size) = match open(&item.path).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    // As in files_api: only types that can't run script show in the browser.
    let inline = matches!(q.inline.as_deref(), Some("1" | "true"))
        .then(|| sidecar_hostlink::transfer::inline_type(&file_name))
        .flatten();
    let kind = if inline.is_some() {
        "inline"
    } else {
        "attachment"
    };
    let stream = while_unlocked(state, ReaderStream::with_capacity(file, 64 * 1024));
    let mut res = Body::from_stream(stream).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(inline.unwrap_or("application/octet-stream")),
    );
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{kind}; filename*={}",
        encode_filename(&file_name)
    )) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    res
}

/// Saves a stream as a new file (a taken name gets a number) the add-on can read.
async fn save<B: AsRef<[u8]>, E: std::fmt::Display>(
    state: &Arc<AppState>,
    dir: &Place,
    name: &str,
    size: Option<u64>,
    stream: impl Stream<Item = Result<B, E>>,
) -> Result<FileEntry, Response> {
    let room = free(&dir.path).unwrap_or(u64::MAX);
    let store = TransferStore::new(&dir.path, room, u64::MAX);
    let stream = Box::pin(while_unlocked(state.clone(), stream));
    let entry = store
        .put(name, size, stream)
        .await
        .map_err(transfer_error)?;
    // This service creates private files; the add-on runs as someone else.
    set_mode(&dir.path.join(&entry.name), dir.file_mode).map_err(io_error)?;
    Ok(entry)
}

fn set_mode(path: &FsPath, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[derive(Deserialize)]
struct UploadQuery {
    #[serde(default)]
    path: String,
    name: String,
}

async fn folder_upload(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Folder,
    Query(q): Query<UploadQuery>,
    req: Request,
) -> Response {
    let dir = match locate_folder(&state, &id, &name, &q.path) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let size = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let body = req.into_body().into_data_stream();
    match save(&state, &dir, &q.name, size, body).await {
        Ok(e) => (StatusCode::CREATED, Json(e)).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct Mkdir {
    #[serde(default)]
    path: String,
    name: String,
    #[serde(default)]
    rename_if_taken: bool,
}

async fn folder_mkdir(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Folder,
    Json(b): Json<Mkdir>,
) -> Response {
    let dir = match locate_folder(&state, &id, &name, &b.path) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let mut wanted = b.name.clone();
    for n in 1..1000 {
        if let Err(e) = check_name(&wanted) {
            return transfer_error(e);
        }
        let new = dir.path.join(&wanted);
        match std::fs::create_dir(&new).and_then(|()| set_mode(&new, dir.folder_mode)) {
            Ok(()) => {
                return (StatusCode::CREATED, Json(json!({ "name": wanted }))).into_response()
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && b.rename_if_taken => {
                wanted = format!("{} ({n})", b.name);
            }
            Err(e) => return io_error(e),
        }
    }
    io_error(std::io::ErrorKind::AlreadyExists.into())
}

#[derive(Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Side {
    Vault,
    Transfer,
}

#[derive(Deserialize)]
struct CopyIn {
    from: Side,
    /// A file's id in the vault, or its name in the transfer area.
    item: String,
    #[serde(default)]
    path: String,
}

async fn folder_copy_in(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Folder,
    Json(b): Json<CopyIn>,
) -> Response {
    let dir = match locate_folder(&state, &id, &name, &b.path) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let saved = match b.from {
        Side::Vault => {
            if !is_safe_name(&b.item) {
                return not_found();
            }
            let (entry, stream) = match state.files.open(&state.vault, &b.item).await {
                Ok(v) => v,
                Err(e) => return e.into_response(),
            };
            save(&state, &dir, &entry.name, Some(entry.size), stream).await
        }
        Side::Transfer => {
            let path = match state.hostlink.store.path_of(&b.item).await {
                Ok(p) => p,
                Err(e) => return transfer_error(e),
            };
            match open(&path).await {
                Ok((f, size)) => {
                    save(&state, &dir, &b.item, Some(size), ReaderStream::new(f)).await
                }
                Err(r) => Err(r),
            }
        }
    };
    match saved {
        Ok(e) => (StatusCode::CREATED, Json(e)).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct CopyOut {
    to: Side,
    path: String,
    /// Folder in the vault; the top level without it.
    parent: Option<String>,
}

async fn folder_copy_out(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Folder,
    Json(b): Json<CopyOut>,
) -> Response {
    let (item, file_name) = match locate_item(&state, &id, &name, &b.path) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let file_name = file_name.as_str();
    let (file, size) = match open(&item.path).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let stream = Box::pin(while_unlocked(state.clone(), ReaderStream::new(file)));
    match b.to {
        Side::Vault => {
            if b.parent.as_deref().is_some_and(|p| !is_safe_name(p)) {
                return not_found();
            }
            match state
                .files
                .upload(
                    &state.vault,
                    b.parent.as_deref(),
                    file_name,
                    Some(size),
                    stream,
                )
                .await
            {
                Ok(e) => (StatusCode::CREATED, Json(e)).into_response(),
                Err(e) => e.into_response(),
            }
        }
        Side::Transfer => {
            match state
                .hostlink
                .store
                .put(file_name, Some(size), stream)
                .await
            {
                Ok(e) => {
                    state.hostlink.shelf.notify(HostEvent::FilesChanged);
                    (StatusCode::CREATED, Json(e)).into_response()
                }
                Err(e) => transfer_error(e),
            }
        }
    }
}
