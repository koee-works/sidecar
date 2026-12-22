//! USB drives plugged into the Pi, for the Files page (`/api/drives/*`).
//!
//! | Method and path | Does |
//! | :-- | :-- |
//! | `GET /api/drives` | list plugged-in drives |
//! | `POST /api/drives/{id}/open` | have the helper mount one, read-only |
//! | `GET /api/drives/{id}/files?path=A/B` | list a folder on an open drive |
//! | `GET /api/drives/{id}/content?path=A/B.pdf[&inline=1]` | stream a file out |
//! | `POST /api/drives/{id}/copy` | `{path, to: "vault" \| "transfer", parent}` copies a file onto the Sidecar |
//! | `GET /api/drives/copied` | bytes read so far by the copy in progress |
//!
//! Like the rest of Files, all of it needs the vault unlocked. Nothing here writes to a drive;
//! the mount itself is read-only.
//!
//! A drive's content is untrusted. Paths are resolved by the kernel (`openat2`) with symbolic
//! links refused and no way out of the drive, so a crafted drive can't point Sidecar at its own
//! files. Only plain files and folders are shown.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use nix::errno::Errno;
use nix::fcntl::{openat2, OFlag, OpenHow, ResolveFlag};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sidecar_proto::{is_usb_drive_id, Request as HelperRequest};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use crate::files::{FilesError, Kind};
use crate::files_api::{error, file_response, is_inline, saved_to_transfer};
use crate::vault::VaultError;
use crate::{helper, AppState};

/// A folder with more than this shows its first items only.
const MAX_LISTED: usize = 5_000;
const READ_CHUNK: usize = 256 * 1024;

pub struct Drives {
    /// Where open drives are mounted.
    dir: PathBuf,
    copied: AtomicU64,
}

pub fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/drives", get(list))
        .route("/api/drives/copied", get(copied))
        .route("/api/drives/{id}/open", post(open))
        .route("/api/drives/{id}/files", get(folder))
        .route("/api/drives/{id}/content", get(content))
        .route("/api/drives/{id}/copy", post(copy))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_unlocked,
        ))
}

async fn require_unlocked(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    if !state.vault.is_unlocked() {
        return FilesError::Vault(VaultError::Locked).into_response();
    }
    next.run(req).await
}

#[derive(Debug, PartialEq)]
enum DriveError {
    /// Unplugged, or not opened since it was plugged in.
    Closed,
    NotFound,
    /// Its Linux permissions keep Sidecar out.
    NoAccess,
    Read(String),
}

impl From<io::Error> for DriveError {
    fn from(e: io::Error) -> Self {
        match e.raw_os_error().map(Errno::from_raw) {
            Some(Errno::EACCES | Errno::EPERM) => DriveError::NoAccess,
            // ELOOP and EXDEV: a link, or a way out of the drive.
            Some(
                Errno::ENOENT | Errno::ENOTDIR | Errno::ELOOP | Errno::EXDEV | Errno::ENAMETOOLONG,
            ) => DriveError::NotFound,
            _ => DriveError::Read(e.to_string()),
        }
    }
}

impl From<Errno> for DriveError {
    fn from(e: Errno) -> Self {
        io::Error::from(e).into()
    }
}

impl IntoResponse for DriveError {
    fn into_response(self) -> Response {
        match self {
            DriveError::Closed => error(
                StatusCode::NOT_FOUND,
                "drive_closed",
                "That drive isn't open. It may have been unplugged.",
            ),
            DriveError::NotFound => error(
                StatusCode::NOT_FOUND,
                "not_found",
                "That file or folder isn't on the drive.",
            ),
            DriveError::NoAccess => error(
                StatusCode::FORBIDDEN,
                "no_access",
                "That item is private to a user of the Linux computer that made it, so Sidecar can't read it.",
            ),
            DriveError::Read(e) => {
                tracing::warn!("usb drive: {e}");
                error(
                    StatusCode::BAD_GATEWAY,
                    "drive_read",
                    "Sidecar couldn't read from the drive. It may be unplugged or damaged.",
                )
            }
        }
    }
}

#[derive(Debug, PartialEq, Serialize)]
struct Item {
    name: String,
    kind: Kind,
    /// Bytes (0 for folders).
    size: u64,
    /// Unix time in milliseconds, if the drive says.
    modified: Option<u64>,
}

#[derive(Debug, Serialize)]
struct Listing {
    /// Folders first, then files, each by name.
    entries: Vec<Item>,
    /// Items left out: hidden and system files, links, devices, names that aren't UTF-8.
    hidden: usize,
    /// Items left out because the folder is too big.
    more: usize,
}

/// Hidden on the systems that make them, and no use here.
fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
        || ["System Volume Information", "$RECYCLE.BIN"]
            .iter()
            .any(|h| name.eq_ignore_ascii_case(h))
}

fn millis(m: &std::fs::Metadata) -> Option<u64> {
    let t = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(t.as_millis() as u64)
}

impl Drives {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Drives {
            dir: dir.into(),
            copied: AtomicU64::new(0),
        }
    }

    /// Opens something on drive `id`. `path` is relative to the drive, "" for the drive itself.
    fn open_at(&self, id: &str, path: &str, flags: OFlag) -> Result<File, DriveError> {
        if !is_usb_drive_id(id) {
            return Err(DriveError::Closed);
        }
        let root = File::open(self.dir.join(id)).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => DriveError::Closed,
            _ => e.into(),
        })?;
        let how = OpenHow::new()
            // Non-blocking, so a named pipe can't hang the open.
            .flags(flags | OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK)
            .resolve(
                ResolveFlag::RESOLVE_BENEATH
                    | ResolveFlag::RESOLVE_NO_SYMLINKS
                    | ResolveFlag::RESOLVE_NO_XDEV,
            );
        let path = if path.is_empty() { "." } else { path };
        Ok(openat2(&root, path, how)?.into())
    }

    fn list(&self, id: &str, path: &str) -> Result<Listing, DriveError> {
        let dir = self.open_at(id, path, OFlag::O_DIRECTORY)?;
        let mut out = Listing {
            entries: Vec::new(),
            hidden: 0,
            more: 0,
        };
        // Through the open handle, so the folder can't be swapped for a link in between.
        for e in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
            let e = e?;
            let kind = match e.file_type()? {
                t if t.is_dir() => Kind::Folder,
                t if t.is_file() => Kind::File,
                _ => {
                    out.hidden += 1;
                    continue;
                }
            };
            let name = match e.file_name().into_string() {
                Ok(n) if !is_hidden(&n) => n,
                _ => {
                    out.hidden += 1;
                    continue;
                }
            };
            if out.entries.len() >= MAX_LISTED {
                out.more += 1;
                continue;
            }
            // Doesn't follow links. One unreadable item shouldn't hide the rest.
            let meta = e.metadata().ok();
            out.entries.push(Item {
                name,
                kind,
                size: match (&meta, kind) {
                    (Some(m), Kind::File) => m.len(),
                    _ => 0,
                },
                modified: meta.as_ref().and_then(millis),
            });
        }
        out.entries.sort_by_cached_key(|e| {
            (
                e.kind != Kind::Folder,
                e.name.to_lowercase(),
                e.name.clone(),
            )
        });
        Ok(out)
    }

    /// A plain file, with its name and size.
    fn open_file(&self, id: &str, path: &str) -> Result<(File, String, u64), DriveError> {
        let file = self.open_at(id, path, OFlag::empty())?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(DriveError::NotFound);
        }
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        Ok((file, name, meta.len()))
    }
}

/// Drives can be slow (a hard drive spinning up), so file system calls get their own thread.
async fn blocking<T: Send + 'static>(
    state: &Arc<AppState>,
    f: impl FnOnce(&Drives) -> Result<T, DriveError> + Send + 'static,
) -> Result<T, DriveError> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || f(&state.drives))
        .await
        .unwrap_or_else(|e| Err(DriveError::Read(e.to_string())))
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    helper::call(&state.helper_socket, &HelperRequest::UsbDrives)
        .await
        .into_response()
}

async fn open(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    helper::call(&state.helper_socket, &HelperRequest::UsbDriveOpen { id })
        .await
        .into_response()
}

#[derive(Deserialize)]
struct FolderQuery {
    #[serde(default)]
    path: String,
}

async fn folder(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<FolderQuery>,
) -> Response {
    match blocking(&state, move |d| d.list(&id, &q.path)).await {
        Ok(l) => Json(l).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
struct ContentQuery {
    path: String,
    inline: Option<String>,
}

async fn content(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<ContentQuery>,
) -> Response {
    match blocking(&state, move |d| d.open_file(&id, &q.path)).await {
        Ok((file, name, size)) => {
            let body = tokio::fs::File::from_std(file).take(size);
            let body = ReaderStream::with_capacity(body, READ_CHUNK);
            file_response(&name, size, is_inline(&q.inline), body)
        }
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Destination {
    Vault,
    Transfer,
}

#[derive(Deserialize)]
struct Copy {
    path: String,
    to: Destination,
    /// Folder on the Sidecar, for `vault`.
    parent: Option<String>,
}

async fn copy(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(c): Json<Copy>,
) -> Response {
    let (file, name, size) = match blocking(&state, move |d| d.open_file(&id, &c.path)).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    state.drives.copied.store(0, Ordering::Relaxed);
    let counter = state.clone();
    let body = ReaderStream::with_capacity(tokio::fs::File::from_std(file), READ_CHUNK).inspect(
        move |chunk| {
            let n = chunk.as_ref().map_or(0, |b| b.len() as u64);
            counter.drives.copied.fetch_add(n, Ordering::Relaxed);
        },
    );
    match c.to {
        Destination::Vault => {
            let parent = c.parent.filter(|p| !p.is_empty());
            match state
                .files
                .upload(&state.vault, parent.as_deref(), &name, Some(size), body)
                .await
            {
                Ok(e) => (StatusCode::CREATED, Json(e)).into_response(),
                Err(e) => e.into_response(),
            }
        }
        Destination::Transfer => {
            let saved = state.hostlink.store.put(&name, Some(size), body).await;
            saved_to_transfer(&state, saved)
        }
    }
}

/// The page shows one copy at a time, so one number will do.
async fn copied(State(state): State<Arc<AppState>>) -> Response {
    Json(json!({ "bytes": state.drives.copied.load(Ordering::Relaxed) })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn drives() -> (tempfile::TempDir, Drives) {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("usb/sda1");
        fs::create_dir_all(d.join("Photos/2026")).unwrap();
        fs::write(d.join("Photos/beach.jpg"), b"jpeg").unwrap();
        fs::write(d.join("notes.txt"), b"hello").unwrap();
        fs::write(tmp.path().join("secret"), b"vault").unwrap();
        let drives = Drives::new(tmp.path().join("usb"));
        (tmp, drives)
    }

    #[test]
    fn lists_folders_first_and_leaves_out_clutter() {
        let (tmp, d) = drives();
        let root = tmp.path().join("usb/sda1");
        fs::write(root.join("._notes.txt"), b"").unwrap();
        fs::create_dir(root.join("System Volume Information")).unwrap();
        symlink("notes.txt", root.join("link.txt")).unwrap();
        nix::unistd::mkfifo(&root.join("pipe"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        let l = d.list("sda1", "").unwrap();
        let names: Vec<_> = l
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.size))
            .collect();
        assert_eq!(names, [("Photos", 0), ("notes.txt", 5)]);
        assert_eq!((l.hidden, l.more), (4, 0));
        assert_eq!(d.list("sda1", "Photos").unwrap().entries.len(), 2);
    }

    #[test]
    fn nothing_leads_off_the_drive() {
        let (tmp, d) = drives();
        let root = tmp.path().join("usb/sda1");
        symlink(tmp.path(), root.join("out")).unwrap();
        symlink(tmp.path().join("secret"), root.join("secret")).unwrap();
        symlink("notes.txt", root.join("inside")).unwrap();
        fs::create_dir(tmp.path().join("usb/sdb1")).unwrap();
        let absolute = tmp.path().join("secret").display().to_string();
        for path in [
            "secret",
            "out/secret",
            "inside",
            "../../secret",
            "../sdb1",
            "Photos/../../../secret",
            "/etc/passwd",
            &absolute,
            "nothing",
            "notes.txt/x",
            "",
        ] {
            let got = d.open_file("sda1", path).map(|(_, n, _)| n);
            assert_eq!(got, Err(DriveError::NotFound), "{path:?}");
        }
        for path in ["out", "..", "/", "notes.txt"] {
            assert_eq!(
                d.list("sda1", path).unwrap_err(),
                DriveError::NotFound,
                "{path:?}"
            );
        }
        for id in ["..", "", "sda1/../..", "sdc1"] {
            assert_eq!(d.list(id, "").unwrap_err(), DriveError::Closed, "{id:?}");
        }
    }

    #[test]
    fn a_named_pipe_neither_opens_nor_hangs() {
        let (tmp, d) = drives();
        let pipe = tmp.path().join("usb/sda1/pipe");
        nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).unwrap();
        assert_eq!(
            d.open_file("sda1", "pipe").unwrap_err(),
            DriveError::NotFound
        );
    }
}
