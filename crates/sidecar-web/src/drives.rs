//! USB drives plugged into the Pi, for the Files page (`/api/drives/*`).
//!
//! | Method and path | Does |
//! | :-- | :-- |
//! | `GET /api/drives` | list plugged-in drives |
//! | `POST /api/drives/{id}/open` | have the helper mount one |
//! | `POST /api/drives/{id}/eject` | finish writing and unmount it |
//! | `GET /api/drives/{id}/files?path=A/B` | list a folder on an open drive |
//! | `GET /api/drives/{id}/content?path=A/B.pdf[&inline=1]` | stream a file out |
//! | `PUT /api/drives/{id}/files?path=A/B&name=NAME` | streams the body in as a new file in folder A/B |
//! | `POST /api/drives/{id}/folders` | `{path, name, rename_if_taken}` makes a folder in `path` |
//! | `PATCH /api/drives/{id}/item` | `{path, name}` renames |
//! | `DELETE /api/drives/{id}/item?path=A/B` | deletes a file, or a folder and its contents |
//! | `POST /api/drives/{id}/copy` | `{path, to: "vault" \| "transfer" \| "drive", parent, drive}` copies a file off the drive |
//! | `POST /api/drives/{id}/copy-in` | `{from: "vault" \| "transfer", item, path}` copies a file onto the drive |
//! | `GET /api/drives/copied` | bytes read so far by the copy in progress |
//!
//! Like the rest of Files, all of it needs the vault unlocked.
//!
//! People pull out drives without ejecting them. So a new file is written under a temporary name
//! and renamed once complete, nothing is overwritten, and every change is flushed to the drive
//! before it's reported as done.
//!
//! A drive's content is untrusted. Paths are resolved by the kernel (`openat2`) with symbolic
//! links refused and no way out of the drive, so a crafted drive can't point Sidecar at its own
//! files. Only plain files and folders are shown.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use nix::errno::Errno;
use nix::fcntl::{openat2, renameat2, OFlag, OpenHow, RenameFlags, ResolveFlag};
use nix::sys::stat::{mkdirat, Mode};
use nix::sys::statvfs::{fstatvfs, FsFlags};
use nix::unistd::{syncfs, unlinkat, UnlinkatFlags};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sidecar_hostlink::serve::{self, file_response, Wanted};
use sidecar_proto::{is_usb_drive_id, Request as HelperRequest};
use tokio::io::AsyncWriteExt;
use tokio::sync::{RwLock, RwLockReadGuard};
use tokio_util::io::ReaderStream;

use crate::files::{check_name, numbered, FilesError, Kind};
use crate::files_api::{counts_as_use, error, is_inline, saved_to_transfer};
use crate::vault::{is_safe_name, new_id, VaultError};
use crate::{helper, AppState};

/// A folder with more than this shows its first items only.
const MAX_LISTED: usize = 5_000;
const PART_PREFIX: &str = ".sidecar-part-";
const READ_CHUNK: usize = 256 * 1024;

pub struct Drives {
    /// Where open drives are mounted.
    dir: PathBuf,
    copied: AtomicU64,
    /// Read-held by everything that writes to a drive, write-held while ejecting one.
    writing: RwLock<()>,
}

pub fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/drives", get(list))
        .route("/api/drives/copied", get(copied))
        .route("/api/drives/{id}/open", post(open))
        .route("/api/drives/{id}/files", get(folder).put(upload))
        .route("/api/drives/{id}/folders", post(make_folder))
        .route("/api/drives/{id}/item", patch(rename).delete(delete))
        .route("/api/drives/{id}/eject", post(eject))
        .route("/api/drives/{id}/copy-in", post(copy_in))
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
    BadName(String),
    Exists(String),
    Full,
    TooBig,
    ReadOnly,
    /// What was being copied onto the drive broke off.
    Source(String),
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
            Some(Errno::ENOSPC | Errno::EDQUOT) => DriveError::Full,
            Some(Errno::EFBIG) => DriveError::TooBig,
            Some(Errno::EROFS) => DriveError::ReadOnly,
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
                "That item is private to a user of the Linux computer that made it, so Sidecar can't use it.",
            ),
            DriveError::BadName(why) => error(StatusCode::BAD_REQUEST, "invalid", why),
            DriveError::Exists(name) => error(
                StatusCode::CONFLICT,
                "exists",
                format!("There's already something called “{name}” in that folder."),
            ),
            DriveError::Full => error(
                StatusCode::INSUFFICIENT_STORAGE,
                "drive_full",
                "There isn't enough room on the drive.",
            ),
            DriveError::TooBig => error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "That file is too big for the drive's format. FAT drives hold files up to 4 GB.",
            ),
            DriveError::ReadOnly => error(
                StatusCode::FORBIDDEN,
                "read_only",
                "Sidecar can only read that drive.",
            ),
            DriveError::Source(e) => error(
                StatusCode::BAD_REQUEST,
                "interrupted",
                format!("The copy stopped part way: {e}"),
            ),
            DriveError::Read(e) => {
                tracing::warn!("usb drive: {e}");
                error(
                    StatusCode::BAD_GATEWAY,
                    "drive_read",
                    "Sidecar couldn't use the drive. It may be unplugged or damaged.",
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
    writable: bool,
    free_bytes: Option<u64>,
}

/// Where something new ended up.
#[derive(Debug, PartialEq, Serialize)]
struct Made {
    /// Relative to the drive.
    path: String,
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

/// A name for something new: Sidecar's own rules, plus what Windows and FAT refuse, since that's
/// where drives go.
fn check_new_name(name: &str) -> Result<&str, DriveError> {
    let name = check_name(name.trim()).map_err(|e| DriveError::BadName(e.to_string()))?;
    if name.ends_with('.') || name.contains(['<', '>', ':', '"', '|', '?', '*']) {
        return Err(DriveError::BadName(
            "That name can't be used on a drive: Windows doesn't allow < > : \" | ? * or a dot at the end."
                .into(),
        ));
    }
    Ok(name)
}

/// Tries `name`, then `name (1)` and so on, until `make` finds one that's free.
fn first_free(
    name: &str,
    kind: Kind,
    make: impl Fn(&str) -> nix::Result<()>,
) -> Result<String, DriveError> {
    for n in 0..1000 {
        let candidate = match n {
            0 => name.to_string(),
            n => numbered(name, n, kind),
        };
        match make(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(Errno::EEXIST) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(DriveError::Exists(name.to_string()))
}

/// An unfinished file. Removed when dropped, so a stopped copy leaves nothing behind.
struct Part {
    folder: OwnedFd,
    name: String,
}

impl Drop for Part {
    fn drop(&mut self) {
        // Already renamed into place: nothing there.
        let _ = unlinkat(&self.folder, self.name.as_str(), UnlinkatFlags::NoRemoveDir);
    }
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
            writing: RwLock::new(()),
        }
    }

    /// Opens something on drive `id`. `path` is relative to the drive, "" for the drive itself.
    fn open_at(&self, id: &str, path: &str, flags: OFlag) -> Result<File, DriveError> {
        self.open_with(id, path, flags | OFlag::O_RDONLY, Mode::empty())
    }

    fn open_with(
        &self,
        id: &str,
        path: &str,
        flags: OFlag,
        mode: Mode,
    ) -> Result<File, DriveError> {
        if !is_usb_drive_id(id) {
            return Err(DriveError::Closed);
        }
        let root = File::open(self.dir.join(id)).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => DriveError::Closed,
            _ => e.into(),
        })?;
        let how = OpenHow::new()
            // Non-blocking, so a named pipe can't hang the open.
            .flags(flags | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK)
            .mode(mode)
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
        let fs = fstatvfs(&dir).ok();
        let mut out = Listing {
            entries: Vec::new(),
            hidden: 0,
            more: 0,
            writable: fs.is_some_and(|f| !f.flags().contains(FsFlags::ST_RDONLY)),
            free_bytes: fs.map(|f| f.blocks_available().saturating_mul(f.fragment_size())),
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

    /// The folder holding `path`, and the name in it.
    fn parent_of<'a>(&self, id: &str, path: &'a str) -> Result<(File, &'a str), DriveError> {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        if matches!(name, "" | "." | "..") {
            return Err(DriveError::NotFound);
        }
        Ok((self.open_at(id, folder, OFlag::O_DIRECTORY)?, name))
    }

    fn make_folder(
        &self,
        id: &str,
        folder: &str,
        name: &str,
        rename_if_taken: bool,
    ) -> Result<Made, DriveError> {
        let name = check_new_name(name)?;
        let dir = self.open_at(id, folder, OFlag::O_DIRECTORY)?;
        let make = |n: &str| mkdirat(&dir, n, Mode::S_IRWXU);
        let name = if rename_if_taken {
            first_free(name, Kind::Folder, make)?
        } else {
            match make(name) {
                Ok(()) => name.to_string(),
                Err(Errno::EEXIST) => return Err(DriveError::Exists(name.into())),
                Err(e) => return Err(e.into()),
            }
        };
        syncfs(&dir)?;
        Ok(Made {
            path: join(folder, &name),
        })
    }

    fn rename(&self, id: &str, path: &str, new: &str) -> Result<Made, DriveError> {
        let new = check_new_name(new)?;
        let (dir, old) = self.parent_of(id, path)?;
        let mv =
            |from: &str, to: &str| renameat2(&dir, from, &dir, to, RenameFlags::RENAME_NOREPLACE);
        if old != new {
            if old.to_lowercase() == new.to_lowercase() {
                // FAT and NTFS ignore case, so there "a" is in the way of "A". Step aside first.
                let aside = part_name()?;
                mv(old, &aside)?;
                if let Err(e) = mv(&aside, new) {
                    mv(&aside, old)?;
                    return Err(taken(e, new));
                }
            } else {
                mv(old, new).map_err(|e| taken(e, new))?;
            }
            syncfs(&dir)?;
        }
        let folder = path.rsplit_once('/').map_or("", |(f, _)| f);
        Ok(Made {
            path: join(folder, new),
        })
    }

    fn delete(&self, id: &str, path: &str) -> Result<(), DriveError> {
        let (dir, name) = self.parent_of(id, path)?;
        // Through the open handle. Neither call follows links, inside the folder or at its top.
        let at = PathBuf::from(format!("/proc/self/fd/{}/{name}", dir.as_raw_fd()));
        if std::fs::symlink_metadata(&at)?.is_dir() {
            std::fs::remove_dir_all(&at)?;
        } else {
            std::fs::remove_file(&at)?;
        }
        syncfs(&dir)?;
        Ok(())
    }

    /// Starts a new file in `folder`.
    fn start(&self, id: &str, folder: &str, size: Option<u64>) -> Result<(File, Part), DriveError> {
        let dir = self.open_at(id, folder, OFlag::O_DIRECTORY)?;
        let fs = fstatvfs(&dir)?;
        let free = fs.blocks_available().saturating_mul(fs.fragment_size());
        if fs.flags().contains(FsFlags::ST_RDONLY) {
            return Err(DriveError::ReadOnly);
        }
        if size.is_some_and(|s| s > free) {
            return Err(DriveError::Full);
        }
        let part = Part {
            folder: dir.into(),
            name: part_name()?,
        };
        let how = OpenHow::new()
            .flags(OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC)
            .mode(Mode::S_IRUSR | Mode::S_IWUSR)
            .resolve(ResolveFlag::RESOLVE_BENEATH | ResolveFlag::RESOLVE_NO_SYMLINKS);
        let file = openat2(&part.folder, part.name.as_str(), how)?;
        Ok((file.into(), part))
    }
}

fn part_name() -> Result<String, DriveError> {
    let id = new_id().map_err(|e| DriveError::Read(e.to_string()))?;
    Ok(format!("{PART_PREFIX}{id}"))
}

fn taken(e: Errno, name: &str) -> DriveError {
    match e {
        Errno::EEXIST => DriveError::Exists(name.into()),
        e => e.into(),
    }
}

/// Streams a new file into `folder` on a drive. A taken name gets a number.
async fn save<S, B, E>(
    state: &Arc<AppState>,
    id: &str,
    folder: &str,
    name: &str,
    size: Option<u64>,
    body: S,
) -> Result<Made, DriveError>
where
    S: Stream<Item = Result<B, E>>,
    B: AsRef<[u8]>,
    E: std::fmt::Display,
{
    let name = check_new_name(name)?.to_string();
    let _writing = state.drives.writing.read().await;
    let (id, at) = (id.to_string(), folder.to_string());
    let (file, part) = blocking(state, move |d| d.start(&id, &at, size)).await?;
    let mut file = tokio::fs::File::from_std(file);
    let mut body = std::pin::pin!(body);
    let mut written: u64 = 0;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| DriveError::Source(e.to_string()))?;
        file.write_all(chunk.as_ref()).await?;
        written += chunk.as_ref().len() as u64;
    }
    if size.is_some_and(|s| s != written) {
        return Err(DriveError::Source("its size changed".into()));
    }
    // Its content has to be on the drive before its name says it is.
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    let name = blocking(state, move |_| {
        let name = first_free(&name, Kind::File, |n| {
            let (dir, flags) = (&part.folder, RenameFlags::RENAME_NOREPLACE);
            renameat2(dir, part.name.as_str(), dir, n, flags)
        })?;
        syncfs(&part.folder)?;
        Ok(name)
    })
    .await?;
    Ok(Made {
        path: join(folder, &name),
    })
}

fn made(r: Result<Made, DriveError>) -> Response {
    match r {
        Ok(m) => (StatusCode::CREATED, Json(m)).into_response(),
        Err(e) => e.into_response(),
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

/// Refuses while something is being written, instead of cutting it off.
async fn eject(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let Ok(_idle) = state.drives.writing.try_write() else {
        return error(
            StatusCode::CONFLICT,
            "busy",
            "Sidecar is still writing to a USB drive. Wait for that to finish, then eject.",
        );
    };
    helper::call(&state.helper_socket, &HelperRequest::UsbDriveEject { id })
        .await
        .into_response()
}

#[derive(Deserialize)]
struct UploadQuery {
    #[serde(default)]
    path: String,
    name: String,
}

async fn upload(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<UploadQuery>,
    req: Request,
) -> Response {
    let size = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let body = req.into_body().into_data_stream();
    made(save(&state, &id, &q.path, &q.name, size, body).await)
}

#[derive(Deserialize)]
struct NewFolder {
    #[serde(default)]
    path: String,
    name: String,
    #[serde(default)]
    rename_if_taken: bool,
}

/// Changes that take a moment: run on their own thread, never during an eject.
async fn write<T: Send + 'static>(
    state: &Arc<AppState>,
    f: impl FnOnce(&Drives) -> Result<T, DriveError> + Send + 'static,
) -> Result<T, DriveError> {
    let _writing: RwLockReadGuard<()> = state.drives.writing.read().await;
    blocking(state, f).await
}

async fn make_folder(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(b): Json<NewFolder>,
) -> Response {
    made(
        write(&state, move |d| {
            d.make_folder(&id, &b.path, &b.name, b.rename_if_taken)
        })
        .await,
    )
}

#[derive(Deserialize)]
struct Rename {
    path: String,
    name: String,
}

async fn rename(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(b): Json<Rename>,
) -> Response {
    match write(&state, move |d| d.rename(&id, &b.path, &b.name)).await {
        Ok(m) => Json(m).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
struct ItemQuery {
    path: String,
}

async fn delete(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<ItemQuery>,
) -> Response {
    match write(&state, move |d| d.delete(&id, &q.path)).await {
        Ok(()) => Json(json!({ "deleted": true })).into_response(),
        Err(e) => e.into_response(),
    }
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
    headers: HeaderMap,
) -> Response {
    match blocking(&state, move |d| d.open_file(&id, &q.path)).await {
        Ok((file, name, size)) => {
            let part = match serve::wanted(&headers, size) {
                Wanted::Whole => None,
                Wanted::Part(p) => Some(p),
                Wanted::Beyond => return serve::beyond(size),
            };
            let file = tokio::fs::File::from_std(file);
            let body = match serve::read_part(file, part, size).await {
                Ok(f) => ReaderStream::with_capacity(f, READ_CHUNK),
                Err(e) => return FilesError::Io(e).into_response(),
            };
            let inline = is_inline(&q.inline);
            if inline {
                file_response(&name, size, inline, part, counts_as_use(state, body))
            } else {
                file_response(&name, size, inline, part, body)
            }
        }
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Destination {
    Vault,
    Transfer,
    Drive,
}

#[derive(Deserialize)]
struct Copy {
    path: String,
    to: Destination,
    /// Folder to copy into: its id for `vault`, its path for `drive`.
    parent: Option<String>,
    /// For `drive`: which one.
    drive: Option<String>,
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
    let body = ReaderStream::with_capacity(tokio::fs::File::from_std(file), READ_CHUNK);
    let body = counted(&state, body);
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
        Destination::Drive => {
            let (drive, folder) = (c.drive.unwrap_or_default(), c.parent.unwrap_or_default());
            made(save(&state, &drive, &folder, &name, Some(size), body).await)
        }
    }
}

/// Counts what passes through, for `/api/drives/copied`.
fn counted<S, B, E>(state: &Arc<AppState>, body: S) -> impl Stream<Item = Result<B, E>>
where
    S: Stream<Item = Result<B, E>>,
    B: AsRef<[u8]>,
{
    state.drives.copied.store(0, Ordering::Relaxed);
    let state = state.clone();
    body.inspect(move |chunk| {
        let n = chunk.as_ref().map_or(0, |b| b.as_ref().len() as u64);
        state.drives.copied.fetch_add(n, Ordering::Relaxed);
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Vault,
    Transfer,
}

#[derive(Deserialize)]
struct CopyIn {
    from: Source,
    /// The file's id in the vault, or its name in the transfer area.
    item: String,
    /// Folder on the drive.
    #[serde(default)]
    path: String,
}

async fn copy_in(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(c): Json<CopyIn>,
) -> Response {
    match c.from {
        Source::Vault => {
            if !is_safe_name(&c.item) {
                return FilesError::NotFound.into_response();
            }
            match state.files.open(&state.vault, &c.item).await {
                Ok((e, body)) => {
                    let body = counted(&state, body);
                    made(save(&state, &id, &c.path, &e.name, Some(e.size), body).await)
                }
                Err(e) => e.into_response(),
            }
        }
        Source::Transfer => {
            let file = match state.hostlink.store.path_of(&c.item).await {
                Ok(p) => tokio::fs::File::open(p).await,
                Err(e) => return error(StatusCode::NOT_FOUND, "not_found", e.to_string()),
            };
            let file = match file {
                Ok(f) => f,
                Err(e) => return FilesError::Io(e).into_response(),
            };
            let size = file.metadata().await.map(|m| m.len()).ok();
            let body = counted(&state, ReaderStream::with_capacity(file, READ_CHUNK));
            made(save(&state, &id, &c.path, &c.item, size, body).await)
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
    fn new_things_never_replace_old_ones() {
        let (tmp, d) = drives();
        let root = tmp.path().join("usb/sda1");
        let made = |r: Result<Made, DriveError>| r.map(|m| m.path);
        assert_eq!(
            made(d.make_folder("sda1", "", "Photos", true)).unwrap(),
            "Photos (1)"
        );
        assert_eq!(
            made(d.make_folder("sda1", "", "Photos", false)),
            Err(DriveError::Exists("Photos".into()))
        );
        assert_eq!(
            made(d.make_folder("sda1", "Photos", "New", false)).unwrap(),
            "Photos/New"
        );
        assert_eq!(
            made(d.rename("sda1", "Photos/beach.jpg", "2026")),
            Err(DriveError::Exists("2026".into()))
        );
        assert_eq!(
            made(d.rename("sda1", "notes.txt", "Notes.txt")).unwrap(),
            "Notes.txt"
        );
        fs::write(root.join("notes.txt"), b"other").unwrap();
        assert!(d.rename("sda1", "notes.txt", "Notes.txt").is_err());
        assert_eq!(fs::read(root.join("notes.txt")).unwrap(), b"other");
        assert_eq!(fs::read(root.join("Notes.txt")).unwrap(), b"hello");
        for bad in ["a:b", "what?", "a/b", "..", ".x", "", "end.", "a\\b"] {
            assert!(
                matches!(
                    d.make_folder("sda1", "", bad, false),
                    Err(DriveError::BadName(_))
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_stopped_copy_leaves_nothing() {
        let (tmp, d) = drives();
        let photos = tmp.path().join("usb/sda1/Photos");
        let before = fs::read_dir(&photos).unwrap().count();
        let (_file, part) = d.start("sda1", "Photos", Some(10)).unwrap();
        assert_eq!(fs::read_dir(&photos).unwrap().count(), before + 1);
        drop(part);
        assert_eq!(fs::read_dir(&photos).unwrap().count(), before);
        assert_eq!(
            d.start("sda1", "", Some(u64::MAX)).err(),
            Some(DriveError::Full)
        );
    }

    #[test]
    fn deleting_and_writing_stay_on_the_drive() {
        let (tmp, d) = drives();
        let root = tmp.path().join("usb/sda1");
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"x").unwrap();
        symlink(&outside, root.join("Photos/out")).unwrap();
        for path in [
            "",
            ".",
            "..",
            "Photos/..",
            "../sda1",
            "Photos/out/keep",
            "../../secret",
        ] {
            assert_eq!(
                d.delete("sda1", path),
                Err(DriveError::NotFound),
                "{path:?}"
            );
        }
        assert!(d.start("sda1", "Photos/out", None).is_err());
        assert!(d.make_folder("sda1", "Photos/out", "x", false).is_err());
        assert!(d.rename("sda1", "Photos/out/keep", "x").is_err());
        d.delete("sda1", "Photos").unwrap();
        assert!(!root.join("Photos").exists());
        assert!(
            outside.join("keep").exists(),
            "the link went, not what it points to"
        );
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
