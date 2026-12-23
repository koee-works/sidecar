//! Files: the owner's own files, stored encrypted in the vault.
//!
//! - The folder tree (names, sizes, dates) is one small encrypted index, `files/index.enc`,
//!   so names never appear on disk.
//! - Each file's content is a separate chunked blob, `files/<random id>.scf` (see
//!   [`crate::vault::BlobSealer`]), so uploads and downloads stream and never need the whole
//!   file in memory.
//! - Uploads are written under a `.part-` name and only renamed into place, together with the
//!   index update, once complete. A cancelled upload leaves nothing behind.
//! - Index changes happen under one lock, so two tabs can't lose each other's changes.
//!
//! Names follow the transfer area's rules (no slashes, control characters or leading dots),
//! and are unique within a folder ignoring case, so a folder copies cleanly to Windows or a
//! Mac.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use sidecar_hostlink::serve::Part;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use zeroize::Zeroizing;

use crate::vault::{
    new_id, Vault, VaultError, BLOB_EXT, STREAM_CHUNK, STREAM_HEADER_LEN, STREAM_SEALED_CHUNK,
};

const APP: &str = "files";
const INDEX: &str = "index";
const PART_PREFIX: &str = ".part-";
const MAX_NAME_BYTES: usize = 200;
/// Folders can nest this deep. Keeps paths sane and recursion bounded.
const MAX_DEPTH: usize = 32;
const MAX_ENTRIES: usize = 100_000;
/// Uploads are refused when they would leave less than this free on the disk.
pub const DISK_RESERVE_BYTES: u64 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Folder,
    File,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    /// `None` for items at the top level.
    pub parent: Option<String>,
    pub name: String,
    pub kind: Kind,
    /// Bytes of content (0 for folders).
    pub size: u64,
    /// Unix time in milliseconds.
    pub modified: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    version: u32,
    entries: BTreeMap<String, Entry>,
}

#[derive(Debug)]
pub enum FilesError {
    Vault(VaultError),
    NotFound,
    BadName(&'static str),
    /// Another item in the folder already has this name.
    Exists(String),
    Invalid(String),
    TooLarge {
        limit: u64,
    },
    Interrupted(String),
    Io(io::Error),
}

impl From<VaultError> for FilesError {
    fn from(e: VaultError) -> Self {
        FilesError::Vault(e)
    }
}

impl From<anyhow::Error> for FilesError {
    fn from(e: anyhow::Error) -> Self {
        FilesError::Vault(VaultError::Other(e))
    }
}

impl From<io::Error> for FilesError {
    fn from(e: io::Error) -> Self {
        FilesError::Io(e)
    }
}

impl std::fmt::Display for FilesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FilesError::Vault(VaultError::Locked) => write!(f, "The vault is locked."),
            FilesError::Vault(VaultError::Other(e)) => write!(f, "{e:#}"),
            FilesError::NotFound => write!(f, "That file or folder is no longer on Sidecar."),
            FilesError::BadName(why) => write!(f, "That name can't be used: {why}."),
            FilesError::Exists(name) => write!(
                f,
                "There's already something called “{name}” in that folder."
            ),
            FilesError::Invalid(why) => write!(f, "{why}"),
            FilesError::TooLarge { limit } => write!(
                f,
                "There isn't room for that file on Sidecar. {} MB is free for files.",
                limit / 1_000_000
            ),
            FilesError::Interrupted(e) => write!(f, "The upload stopped part way: {e}"),
            FilesError::Io(e) => write!(f, "Sidecar couldn't save the file: {e}"),
        }
    }
}

type Result<T> = std::result::Result<T, FilesError>;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Checks a file or folder name. Same rules as the transfer area, plus no `.` or `..`.
pub fn check_name(name: &str) -> Result<&str> {
    if name.is_empty() {
        return Err(FilesError::BadName("it is empty"));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(FilesError::BadName("it is too long"));
    }
    if name.starts_with('.') {
        return Err(FilesError::BadName("it starts with a dot"));
    }
    if name
        .chars()
        .any(|c| c == '/' || c == '\\' || c.is_control())
    {
        return Err(FilesError::BadName(
            "it contains a slash or a control character",
        ));
    }
    if name.ends_with(' ') || name.starts_with(' ') {
        return Err(FilesError::BadName("it starts or ends with a space"));
    }
    Ok(name)
}

/// `report.pdf` -> `report (1).pdf`; folders and names without an extension get the number
/// at the end.
pub(crate) fn numbered(name: &str, n: u32, kind: Kind) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if kind == Kind::File && !stem.is_empty() => {
            format!("{stem} ({n}).{ext}")
        }
        _ => format!("{name} ({n})"),
    }
}

impl Index {
    fn get(&self, id: &str) -> Result<&Entry> {
        self.entries.get(id).ok_or(FilesError::NotFound)
    }

    /// `None` (the top level) or the id of an existing folder.
    fn check_folder(&self, folder: Option<&str>) -> Result<()> {
        match folder {
            None => Ok(()),
            Some(id) => match self.entries.get(id) {
                Some(e) if e.kind == Kind::Folder => Ok(()),
                _ => Err(FilesError::NotFound),
            },
        }
    }

    fn children<'a>(&'a self, folder: Option<&'a str>) -> impl Iterator<Item = &'a Entry> + 'a {
        self.entries
            .values()
            .filter(move |e| e.parent.as_deref() == folder)
    }

    fn name_taken(&self, folder: Option<&str>, name: &str, except: Option<&str>) -> bool {
        let lower = name.to_lowercase();
        self.children(folder)
            .any(|e| Some(e.id.as_str()) != except && e.name.to_lowercase() == lower)
    }

    /// The name itself, or the first numbered variant that's free.
    fn free_name(&self, folder: Option<&str>, name: &str, kind: Kind) -> Result<String> {
        if !self.name_taken(folder, name, None) {
            return Ok(name.to_string());
        }
        for n in 1..1000 {
            let candidate = numbered(name, n, kind);
            if candidate.len() > MAX_NAME_BYTES {
                return Err(FilesError::BadName("it is too long"));
            }
            if !self.name_taken(folder, &candidate, None) {
                return Ok(candidate);
            }
        }
        Err(FilesError::Exists(name.to_string()))
    }

    /// Folders from the top level down to `id` (inclusive).
    fn path(&self, id: &str) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        let mut cur = Some(id.to_string());
        while let Some(c) = cur {
            let e = self.get(&c)?;
            out.push(e.clone());
            cur = e.parent.clone();
            if out.len() > MAX_DEPTH + 1 {
                return Err(anyhow::anyhow!("folder loop in the files index").into());
            }
        }
        out.reverse();
        Ok(out)
    }

    fn depth(&self, folder: Option<&str>) -> Result<usize> {
        Ok(match folder {
            None => 0,
            Some(id) => self.path(id)?.len(),
        })
    }

    /// `id` and everything inside it.
    fn subtree(&self, id: &str) -> Vec<String> {
        let mut out = vec![id.to_string()];
        let mut i = 0;
        while i < out.len() {
            let cur = out[i].clone();
            out.extend(self.children(Some(&cur)).map(|e| e.id.clone()));
            i += 1;
        }
        out
    }

    fn used_bytes(&self) -> u64 {
        self.entries.values().map(|e| e.size).sum()
    }

    fn check_room(&self) -> Result<()> {
        if self.entries.len() >= MAX_ENTRIES {
            return Err(FilesError::Invalid(format!(
                "Sidecar can keep up to {MAX_ENTRIES} files and folders."
            )));
        }
        Ok(())
    }
}

/// A folder listing.
#[derive(Debug, Serialize)]
pub struct Listing {
    /// The folder shown, `None` at the top level.
    pub folder: Option<Entry>,
    /// Folders from the top level down to this one.
    pub path: Vec<Entry>,
    /// Folders first, then files, each by name.
    pub entries: Vec<Entry>,
    pub used_bytes: u64,
    /// Space left for files on the disk, after the reserve. `None` if unknown.
    pub free_bytes: Option<u64>,
}

/// What a rename or move changes.
#[derive(Debug, Deserialize)]
pub struct Change {
    pub name: Option<String>,
    /// Move into this folder. `Some(None)` (JSON `null`) is the top level.
    #[serde(default, deserialize_with = "double_option")]
    pub parent: Option<Option<String>>,
}

fn double_option<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

/// The owner's files. One per process.
pub struct Files {
    /// Serialises every change to the index.
    lock: Mutex<SweepState>,
    dir: PathBuf,
}

#[derive(Default)]
struct SweepState {
    /// Orphaned blobs have been cleared since the process started.
    swept: bool,
}

/// Free and total bytes on the file system holding `dir`.
fn disk_space(dir: &Path) -> Option<(u64, u64)> {
    let mut probe = dir.to_path_buf();
    while !probe.exists() {
        probe = probe.parent()?.to_path_buf();
    }
    let st = nix::sys::statvfs::statvfs(&probe).ok()?;
    let bytes = |blocks: u64| blocks.saturating_mul(st.fragment_size() as u64);
    Some((
        bytes(st.blocks_available() as u64),
        bytes(st.blocks() as u64),
    ))
}

/// Free bytes on the file system holding `dir`.
pub fn disk_free(dir: &Path) -> Option<u64> {
    disk_space(dir).map(|(free, _)| free)
}

impl Files {
    /// `vault_dir` is the vault's directory (the one holding `vault.json`).
    pub fn new(vault_dir: &Path) -> Self {
        Files {
            lock: Mutex::new(SweepState::default()),
            dir: vault_dir.join(APP),
        }
    }

    /// Removes uploads left half done by a crash. Needs no key, so it runs at startup.
    pub fn prepare(&self) -> io::Result<()> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with(PART_PREFIX) {
                let _ = std::fs::remove_file(e.path());
            }
        }
        Ok(())
    }

    fn load(&self, vault: &Vault) -> Result<Index> {
        match vault.read(APP, INDEX)? {
            None => Ok(Index {
                version: 1,
                ..Default::default()
            }),
            Some(raw) => serde_json::from_slice(&raw)
                .map_err(|e| anyhow::anyhow!("the files index is damaged: {e}").into()),
        }
    }

    fn save(&self, vault: &Vault, index: &Index) -> Result<()> {
        let json = Zeroizing::new(serde_json::to_vec(index).expect("serialisable"));
        vault.write(APP, INDEX, &json)?;
        Ok(())
    }

    /// Runs `f` on the index under the lock, saving it afterwards if `f` returns `true`.
    fn with_index<R>(
        &self,
        vault: &Vault,
        f: impl FnOnce(&mut Index) -> Result<(R, bool)>,
    ) -> Result<R> {
        let mut state = self.lock.lock().unwrap();
        let mut index = self.load(vault)?;
        if !state.swept {
            self.sweep(&index);
            state.swept = true;
        }
        let (r, changed) = f(&mut index)?;
        if changed {
            self.save(vault, &index)?;
        }
        Ok(r)
    }

    /// Deletes blobs no index entry points to (left by a crash between steps). Called with
    /// the lock held, so no upload is between its rename and its index update.
    fn sweep(&self, index: &Index) {
        let known: HashSet<&str> = index
            .entries
            .values()
            .filter(|e| e.kind == Kind::File)
            .map(|e| e.id.as_str())
            .collect();
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(id) = name.strip_suffix(BLOB_EXT) {
                if !known.contains(id) {
                    tracing::info!("files: removing orphaned blob {name}");
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }

    /// Free and total bytes on the file system holding the files.
    pub fn disk_space(&self) -> Option<(u64, u64)> {
        disk_space(&self.dir)
    }

    pub fn free_bytes(&self) -> Option<u64> {
        disk_free(&self.dir).map(|f| f.saturating_sub(DISK_RESERVE_BYTES))
    }

    pub fn list(&self, vault: &Vault, folder: Option<&str>) -> Result<Listing> {
        let (folder_entry, path, mut entries, used) = self.with_index(vault, |ix| {
            ix.check_folder(folder)?;
            let path = match folder {
                Some(id) => ix.path(id)?,
                None => Vec::new(),
            };
            let entries: Vec<Entry> = ix.children(folder).cloned().collect();
            let folder_entry = folder.map(|id| ix.get(id).cloned()).transpose()?;
            Ok(((folder_entry, path, entries, ix.used_bytes()), false))
        })?;
        entries.sort_by(|a, b| {
            (a.kind != Kind::Folder)
                .cmp(&(b.kind != Kind::Folder))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(Listing {
            folder: folder_entry,
            path,
            entries,
            used_bytes: used,
            free_bytes: self.free_bytes(),
        })
    }

    pub fn get(&self, vault: &Vault, id: &str) -> Result<Entry> {
        self.with_index(vault, |ix| Ok((ix.get(id)?.clone(), false)))
    }

    /// Makes a folder. With `rename_if_taken`, a taken name gets a number instead of failing
    /// (used when copying a folder in).
    pub fn create_folder(
        &self,
        vault: &Vault,
        parent: Option<&str>,
        name: &str,
        rename_if_taken: bool,
    ) -> Result<Entry> {
        let name = check_name(name.trim())?.to_string();
        let id = new_id()?;
        self.with_index(vault, |ix| {
            ix.check_folder(parent)?;
            ix.check_room()?;
            if ix.depth(parent)? >= MAX_DEPTH {
                return Err(FilesError::Invalid(format!(
                    "Folders can be nested up to {MAX_DEPTH} deep."
                )));
            }
            let name = if rename_if_taken {
                ix.free_name(parent, &name, Kind::Folder)?
            } else if ix.name_taken(parent, &name, None) {
                return Err(FilesError::Exists(name));
            } else {
                name
            };
            let e = Entry {
                id: id.clone(),
                parent: parent.map(str::to_owned),
                name,
                kind: Kind::Folder,
                size: 0,
                modified: now_ms(),
            };
            ix.entries.insert(id, e.clone());
            Ok((e, true))
        })
    }

    /// Renames and/or moves an item.
    pub fn change(&self, vault: &Vault, id: &str, change: Change) -> Result<Entry> {
        let new_name = change
            .name
            .as_deref()
            .map(|n| check_name(n.trim()).map(str::to_owned))
            .transpose()?;
        self.with_index(vault, |ix| {
            let cur = ix.get(id)?.clone();
            let parent = match &change.parent {
                Some(p) => p.clone(),
                None => cur.parent.clone(),
            };
            ix.check_folder(parent.as_deref())?;
            if let Some(p) = &parent {
                // A folder can't go inside itself.
                if ix.path(p)?.iter().any(|e| e.id == id) {
                    return Err(FilesError::Invalid(
                        "A folder can't be moved inside itself.".into(),
                    ));
                }
                let below = ix.subtree(id).len().min(MAX_DEPTH);
                if cur.kind == Kind::Folder && ix.depth(Some(p))? + below > MAX_DEPTH {
                    return Err(FilesError::Invalid(format!(
                        "Folders can be nested up to {MAX_DEPTH} deep."
                    )));
                }
            }
            let name = new_name.clone().unwrap_or_else(|| cur.name.clone());
            if ix.name_taken(parent.as_deref(), &name, Some(id)) {
                return Err(FilesError::Exists(name));
            }
            let e = ix.entries.get_mut(id).expect("checked");
            e.name = name;
            e.parent = parent;
            e.modified = now_ms();
            Ok((e.clone(), true))
        })
    }

    /// Deletes an item, and everything inside it for a folder. Returns how many items went.
    pub fn delete(&self, vault: &Vault, id: &str) -> Result<usize> {
        let blobs = self.with_index(vault, |ix| {
            ix.get(id)?;
            let ids = ix.subtree(id);
            let mut blobs = Vec::new();
            for i in &ids {
                if let Some(e) = ix.entries.remove(i) {
                    if e.kind == Kind::File {
                        blobs.push(e.id);
                    }
                }
            }
            Ok(((ids.len(), blobs), true))
        })?;
        for b in &blobs.1 {
            let _ = std::fs::remove_file(self.dir.join(format!("{b}{BLOB_EXT}")));
        }
        Ok(blobs.0)
    }

    /// Streams new content into an encrypted blob and adds it to `parent`. A taken name gets
    /// a number. Nothing is kept if the stream fails or is too large.
    pub async fn upload<S, B, E>(
        &self,
        vault: &Vault,
        parent: Option<&str>,
        name: &str,
        declared_len: Option<u64>,
        mut body: S,
    ) -> Result<Entry>
    where
        S: Stream<Item = std::result::Result<B, E>> + Unpin,
        B: AsRef<[u8]>,
        E: std::fmt::Display,
    {
        let name = check_name(name.trim())?.to_string();
        // Fail early on a missing folder, before taking the whole upload.
        self.with_index(vault, |ix| {
            ix.check_folder(parent)?;
            ix.check_room()?;
            Ok(((), false))
        })?;
        let limit = self.free_bytes().unwrap_or(u64::MAX);
        if declared_len.is_some_and(|n| n > limit) {
            return Err(FilesError::TooLarge { limit });
        }

        let id = new_id()?;
        let (final_path, mut sealer) = vault.blob_sealer(APP, &id)?;
        tokio::fs::create_dir_all(&self.dir).await?;
        let tmp = self.dir.join(format!("{PART_PREFIX}{id}"));

        let written = async {
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .await?;
            file.write_all(&sealer.header()).await?;
            let mut buf = Zeroizing::new(Vec::with_capacity(STREAM_CHUNK * 2));
            let mut written: u64 = 0;
            while let Some(chunk) = body.next().await {
                let chunk = chunk.map_err(|e| FilesError::Interrupted(e.to_string()))?;
                let bytes = chunk.as_ref();
                written += bytes.len() as u64;
                if written > limit {
                    return Err(FilesError::TooLarge { limit });
                }
                buf.extend_from_slice(bytes);
                // Keep at least one byte back, so the last chunk is always the short one.
                while buf.len() > STREAM_CHUNK {
                    let sealed = sealer.seal(&buf[..STREAM_CHUNK], false)?;
                    file.write_all(&sealed).await?;
                    buf.drain(..STREAM_CHUNK);
                }
            }
            if buf.len() == STREAM_CHUNK {
                let sealed = sealer.seal(&buf, false)?;
                file.write_all(&sealed).await?;
                buf.clear();
            }
            let sealed = sealer.seal(&buf, true)?;
            file.write_all(&sealed).await?;
            file.sync_all().await?;
            Ok(written)
        }
        .await;
        let written = match written {
            Ok(n) => n,
            Err(e) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(e);
            }
        };

        let result = self.with_index(vault, |ix| {
            ix.check_folder(parent)?;
            let name = ix.free_name(parent, &name, Kind::File)?;
            std::fs::rename(&tmp, &final_path)?;
            let e = Entry {
                id: id.clone(),
                parent: parent.map(str::to_owned),
                name,
                kind: Kind::File,
                size: written,
                modified: now_ms(),
            };
            ix.entries.insert(id.clone(), e.clone());
            Ok((e, true))
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::remove_file(&final_path);
        }
        result
    }

    /// The decrypted content of a file, as a stream of chunks. The stream ends with an error
    /// if the file was damaged or cut short, so a download fails instead of being wrong.
    pub async fn open(
        &self,
        vault: &Vault,
        id: &str,
    ) -> Result<(
        Entry,
        impl Stream<Item = io::Result<Vec<u8>>> + Send + 'static,
    )> {
        let whole = |_| Ok::<_, std::convert::Infallible>(None);
        let Ok((entry, _, stream)) = self.open_part(vault, id, whole).await?;
        Ok((entry, stream))
    }

    /// Opens a file to read the part that `choose` picks once it knows the size (`None`: all
    /// of it). `choose` can also turn the request down.
    pub async fn open_part<E>(
        &self,
        vault: &Vault,
        id: &str,
        choose: impl FnOnce(u64) -> std::result::Result<Option<Part>, E>,
    ) -> Result<
        std::result::Result<
            (
                Entry,
                Option<Part>,
                impl Stream<Item = io::Result<Vec<u8>>> + Send + 'static,
            ),
            E,
        >,
    > {
        let entry = self.get(vault, id)?;
        if entry.kind != Kind::File {
            return Err(FilesError::NotFound);
        }
        let part = match choose(entry.size) {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        let (path, mut opener) = vault.blob_opener(APP, id)?;
        let mut file = match tokio::fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(FilesError::NotFound),
            Err(e) => return Err(e.into()),
        };
        let mut header = [0u8; STREAM_HEADER_LEN];
        file.read_exact(&mut header).await?;
        opener.read_header(&header)?;

        // A part starts inside some chunk: go to that chunk and drop what comes before.
        let mut skip = 0;
        let mut left = None;
        if let Some(p) = part {
            let chunk = p.start / STREAM_CHUNK as u64;
            opener.skip_to(u32::try_from(chunk).map_err(|_| bad_data("the file is too long"))?);
            let at = STREAM_HEADER_LEN as u64 + chunk * STREAM_SEALED_CHUNK as u64;
            file.seek(io::SeekFrom::Start(at)).await?;
            skip = (p.start % STREAM_CHUNK as u64) as usize;
            left = Some(p.len);
        }

        let start = Some((file, opener, skip, left));
        let stream = futures_util::stream::unfold(start, |state| async move {
            let (mut file, mut opener, skip, left) = state?;
            if left == Some(0) {
                return None;
            }
            if opener.finished() {
                // Anything after the last chunk means the file was tampered with.
                let mut extra = [0u8; 1];
                return match file.read(&mut extra).await {
                    Ok(0) => None,
                    Ok(_) => Some((Err(bad_data("data after the end of the file")), None)),
                    Err(e) => Some((Err(e), None)),
                };
            }
            let mut sealed = vec![0u8; STREAM_SEALED_CHUNK];
            let mut filled = 0;
            while filled < sealed.len() {
                match file.read(&mut sealed[filled..]).await {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) => return Some((Err(e), None)),
                }
            }
            sealed.truncate(filled);
            if sealed.is_empty() {
                return Some((Err(bad_data("the file was cut short")), None));
            }
            match opener.open(&sealed) {
                // Plain Vec: the body type can't zeroize. The buffer is short-lived.
                Ok(plain) => {
                    let mut out = plain.get(skip..).unwrap_or_default().to_vec();
                    let left = left.map(|n| {
                        out.truncate(usize::try_from(n).unwrap_or(usize::MAX));
                        n - out.len() as u64
                    });
                    Some((Ok(out), Some((file, opener, 0, left))))
                }
                Err(e) => Some((Err(bad_data(&e.to_string())), None)),
            }
        });
        Ok(Ok((entry, part, stream)))
    }
}

fn bad_data(msg: &str) -> io::Error {
    tracing::warn!("files: {msg}");
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::KdfParams;
    use std::time::Duration;

    fn setup() -> (tempfile::TempDir, Vault, Files) {
        let tmp = tempfile::tempdir().unwrap();
        let v = Vault::new(
            tmp.path(),
            KdfParams {
                memory_kib: 1024,
                iterations: 1,
                parallelism: 1,
            },
            Duration::from_secs(600),
        );
        v.setup("correct horse battery", crate::vault::VaultMode::Separate)
            .unwrap();
        let f = Files::new(tmp.path());
        (tmp, v, f)
    }

    fn body(
        data: &[u8],
        piece: usize,
    ) -> impl Stream<Item = std::result::Result<Vec<u8>, String>> + Unpin {
        let parts: Vec<_> = data.chunks(piece.max(1)).map(|c| Ok(c.to_vec())).collect();
        futures_util::stream::iter(parts)
    }

    async fn read_all(f: &Files, v: &Vault, id: &str) -> io::Result<Vec<u8>> {
        let (_, s) = f
            .open(v, id)
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        let mut s = std::pin::pin!(s);
        let mut out = Vec::new();
        while let Some(c) = s.next().await {
            out.extend(c?);
        }
        Ok(out)
    }

    #[tokio::test]
    async fn upload_download_round_trip() {
        let (_t, v, f) = setup();
        for len in [0usize, 5, STREAM_CHUNK, STREAM_CHUNK + 1, STREAM_CHUNK * 3] {
            let data: Vec<u8> = (0..len).map(|i| (i % 253) as u8).collect();
            let e = f
                .upload(&v, None, "data.bin", Some(len as u64), body(&data, 10_000))
                .await
                .unwrap();
            assert_eq!(e.size, len as u64);
            assert_eq!(read_all(&f, &v, &e.id).await.unwrap(), data, "len {len}");
        }
        // Duplicate names were numbered.
        let names: Vec<_> = f
            .list(&v, None)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert!(names.contains(&"data.bin".to_string()));
        assert!(names.contains(&"data (4).bin".to_string()));
    }

    #[tokio::test]
    async fn names_never_reach_the_disk() {
        let (t, v, f) = setup();
        f.create_folder(&v, None, "Tax returns", false).unwrap();
        f.upload(
            &v,
            None,
            "secret-plan.txt",
            None,
            body(b"launch at dawn", 4),
        )
        .await
        .unwrap();
        for e in walk(t.path()) {
            let raw = std::fs::read(&e).unwrap();
            let name = e.to_string_lossy();
            for needle in ["Tax returns", "secret-plan", "launch at dawn"] {
                assert!(!name.contains(needle));
                assert!(
                    !raw.windows(needle.len()).any(|w| w == needle.as_bytes()),
                    "{name}"
                );
            }
        }
    }

    /// Files in the blob folder other than the index.
    fn blob_dir_files(f: &Files) -> Vec<String> {
        match std::fs::read_dir(&f.dir) {
            Ok(rd) => rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n != "index.enc")
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn walk(p: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(p).unwrap().flatten() {
            if e.path().is_dir() {
                out.extend(walk(&e.path()));
            } else {
                out.push(e.path());
            }
        }
        out
    }

    #[tokio::test]
    async fn folders_rename_move_delete() {
        let (_t, v, f) = setup();
        let docs = f.create_folder(&v, None, "Docs", false).unwrap();
        assert!(matches!(
            f.create_folder(&v, None, "docs", false),
            Err(FilesError::Exists(_))
        ));
        let again = f.create_folder(&v, None, "Docs", true).unwrap();
        assert_eq!(again.name, "Docs (1)");
        let inner = f.create_folder(&v, Some(&docs.id), "Inner", false).unwrap();
        let file = f
            .upload(&v, Some(&inner.id), "a.txt", None, body(b"hi", 1))
            .await
            .unwrap();

        let l = f.list(&v, Some(&inner.id)).unwrap();
        assert_eq!(
            l.path.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["Docs", "Inner"]
        );
        assert_eq!(l.entries.len(), 1);

        // Can't move a folder into itself or its child.
        for target in [&docs.id, &inner.id] {
            assert!(matches!(
                f.change(
                    &v,
                    &docs.id,
                    Change {
                        name: None,
                        parent: Some(Some(target.clone()))
                    }
                ),
                Err(FilesError::Invalid(_))
            ));
        }
        // Rename clash, then a good rename and a move to the top level.
        assert!(matches!(
            f.change(
                &v,
                &again.id,
                Change {
                    name: Some("DOCS".into()),
                    parent: None
                }
            ),
            Err(FilesError::Exists(_))
        ));
        let moved = f
            .change(
                &v,
                &file.id,
                Change {
                    name: Some("b.txt".into()),
                    parent: Some(None),
                },
            )
            .unwrap();
        assert_eq!(
            (moved.name.as_str(), moved.parent.as_deref()),
            ("b.txt", None)
        );
        assert!(matches!(
            f.change(
                &v,
                &file.id,
                Change {
                    name: Some("../x".into()),
                    parent: None
                }
            ),
            Err(FilesError::BadName(_))
        ));

        // Deleting a folder takes its contents and their blobs.
        let deep = f
            .upload(&v, Some(&inner.id), "c.txt", None, body(b"x", 1))
            .await
            .unwrap();
        assert_eq!(f.delete(&v, &docs.id).unwrap(), 3);
        assert!(matches!(f.get(&v, &deep.id), Err(FilesError::NotFound)));
        assert!(!f.dir.join(format!("{}{BLOB_EXT}", deep.id)).exists());
        assert_eq!(read_all(&f, &v, &file.id).await.unwrap(), b"hi");
    }

    #[tokio::test]
    async fn failed_uploads_leave_nothing() {
        let (_t, v, f) = setup();
        let broken = futures_util::stream::iter(vec![
            Ok::<Vec<u8>, String>(vec![1; 100_000]),
            Err("connection reset".into()),
        ]);
        assert!(matches!(
            f.upload(&v, None, "x", None, broken).await,
            Err(FilesError::Interrupted(_))
        ));
        assert!(matches!(
            f.upload(&v, Some("0000000000000000"), "x", None, body(b"x", 1))
                .await,
            Err(FilesError::NotFound)
        ));
        assert!(f.list(&v, None).unwrap().entries.is_empty());
        assert!(blob_dir_files(&f).is_empty());
    }

    #[tokio::test]
    async fn orphans_are_swept_and_locked_vault_refuses() {
        let (_t, v, f) = setup();
        f.list(&v, None).unwrap();
        std::fs::create_dir_all(&f.dir).unwrap();
        std::fs::write(f.dir.join(format!("deadbeefdeadbeef{BLOB_EXT}")), b"junk").unwrap();
        std::fs::write(f.dir.join(format!("{PART_PREFIX}abc")), b"junk").unwrap();
        // A fresh process sweeps on first use, and clears parts at startup.
        let f2 = Files::new(f.dir.parent().unwrap());
        f2.prepare().unwrap();
        f2.list(&v, None).unwrap();
        assert!(blob_dir_files(&f).is_empty());

        v.lock();
        assert!(matches!(
            f2.list(&v, None),
            Err(FilesError::Vault(VaultError::Locked))
        ));
    }

    #[tokio::test]
    async fn tampered_file_fails_the_download() {
        let (_t, v, f) = setup();
        let data = vec![7u8; STREAM_CHUNK * 2];
        let e = f
            .upload(&v, None, "x", None, body(&data, 4096))
            .await
            .unwrap();
        let path = f.dir.join(format!("{}{BLOB_EXT}", e.id));
        let mut raw = std::fs::read(&path).unwrap();
        raw.truncate(raw.len() - 20);
        std::fs::write(&path, &raw).unwrap();
        assert!(read_all(&f, &v, &e.id).await.is_err());
    }

    #[test]
    fn names() {
        for bad in [
            "", ".", "..", ".hidden", "a/b", "a\\b", " lead", "trail ", "x\u{7}",
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert!(check_name("Résumé 2026.pdf").is_ok());
        assert_eq!(numbered("a.tar.gz", 2, Kind::File), "a.tar (2).gz");
        assert_eq!(numbered("v1.2", 1, Kind::Folder), "v1.2 (1)");
    }
}
