//! The transfer area: a flat folder on the Pi that the host fills by uploading from its
//! browser and empties by downloading. No host software is involved; the browser's own file
//! picker, drag and drop and downloads do the work, so the host user approves every file.
//!
//! Names come from the host, so they are treated as hostile: no paths, no hidden files, no
//! control characters. Uploads stream to a temporary file and are renamed into place only
//! when complete, so a cancelled upload never leaves a half file under a real name.

use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use futures_util::{Stream, StreamExt};
use serde::Serialize;
use tokio::io::AsyncWriteExt;

const MAX_NAME_BYTES: usize = 200;
const PART_PREFIX: &str = ".part-";

#[derive(Debug, Clone)]
pub struct TransferStore {
    dir: PathBuf,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub size: u64,
    pub modified_unix: u64,
}

#[derive(Debug)]
pub enum TransferError {
    BadName(&'static str),
    TooLarge {
        limit: u64,
    },
    NotFound,
    Io(io::Error),
    /// The upload stream broke (client cancelled or connection dropped).
    Interrupted(String),
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransferError::BadName(why) => write!(f, "That file name can't be used: {why}."),
            TransferError::TooLarge { limit } => write!(
                f,
                "There isn't room for that file. The limit is {} MB.",
                limit / 1_000_000
            ),
            TransferError::NotFound => write!(f, "That file is no longer on Sidecar."),
            TransferError::Io(e) => write!(f, "Sidecar couldn't save the file: {e}"),
            TransferError::Interrupted(e) => write!(f, "The upload stopped part way: {e}"),
        }
    }
}

impl From<io::Error> for TransferError {
    fn from(e: io::Error) -> Self {
        TransferError::Io(e)
    }
}

/// Check a file name from the host. Returns it unchanged when acceptable.
pub fn check_name(name: &str) -> Result<&str, TransferError> {
    if name.is_empty() {
        return Err(TransferError::BadName("it is empty"));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(TransferError::BadName("it is too long"));
    }
    if name.starts_with('.') {
        return Err(TransferError::BadName("it starts with a dot"));
    }
    if name
        .chars()
        .any(|c| c == '/' || c == '\\' || c.is_control())
    {
        return Err(TransferError::BadName(
            "it contains a slash or a control character",
        ));
    }
    if name.ends_with(' ') {
        return Err(TransferError::BadName("it ends with a space"));
    }
    Ok(name)
}

/// `report.pdf` -> `report (1).pdf`, `report (2).pdf`, ...
fn numbered(name: &str, n: u32) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    }
}

impl TransferStore {
    pub fn new(dir: impl Into<PathBuf>, max_file_bytes: u64, max_total_bytes: u64) -> Self {
        TransferStore {
            dir: dir.into(),
            max_file_bytes,
            max_total_bytes,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Create the folder and remove temporary files left by an earlier crash.
    pub async fn prepare(&self) -> io::Result<()> {
        tokio::fs::create_dir_all(&self.dir).await?;
        let mut rd = tokio::fs::read_dir(&self.dir).await?;
        while let Some(e) = rd.next_entry().await? {
            if e.file_name().to_string_lossy().starts_with(PART_PREFIX) {
                let _ = tokio::fs::remove_file(e.path()).await;
            }
        }
        Ok(())
    }

    /// Visible files, newest first.
    pub async fn list(&self) -> io::Result<Vec<FileEntry>> {
        let mut out = Vec::new();
        let mut rd = match tokio::fs::read_dir(&self.dir).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e),
        };
        while let Some(e) = rd.next_entry().await? {
            let name = e.file_name().to_string_lossy().into_owned();
            if check_name(&name).is_err() {
                continue;
            }
            let meta = e.metadata().await?;
            if !meta.is_file() {
                continue;
            }
            let modified_unix = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            out.push(FileEntry {
                name,
                size: meta.len(),
                modified_unix,
            });
        }
        out.sort_by(|a, b| {
            b.modified_unix
                .cmp(&a.modified_unix)
                .then(a.name.cmp(&b.name))
        });
        Ok(out)
    }

    async fn used_bytes(&self) -> io::Result<u64> {
        Ok(self.list().await?.iter().map(|f| f.size).sum())
    }

    /// Path of an existing file, after checking its name.
    pub async fn path_of(&self, name: &str) -> Result<PathBuf, TransferError> {
        let path = self.dir.join(check_name(name)?);
        match tokio::fs::symlink_metadata(&path).await {
            Ok(m) if m.is_file() => Ok(path),
            Ok(_) => Err(TransferError::NotFound),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(TransferError::NotFound),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn delete(&self, name: &str) -> Result<(), TransferError> {
        let path = self.path_of(name).await?;
        tokio::fs::remove_file(path).await?;
        Ok(())
    }

    /// Stream an upload into the store. Never overwrites: a taken name gets a number.
    /// Returns the entry as saved.
    pub async fn put<S, B, E>(
        &self,
        name: &str,
        declared_len: Option<u64>,
        mut body: S,
    ) -> Result<FileEntry, TransferError>
    where
        S: Stream<Item = Result<B, E>> + Unpin,
        B: AsRef<[u8]>,
        E: std::fmt::Display,
    {
        let name = check_name(name)?;
        let room = self
            .max_total_bytes
            .saturating_sub(self.used_bytes().await?);
        let limit = self.max_file_bytes.min(room);
        if declared_len.is_some_and(|n| n > limit) {
            return Err(TransferError::TooLarge { limit });
        }

        tokio::fs::create_dir_all(&self.dir).await?;
        let tmp = self.dir.join(format!(
            "{PART_PREFIX}{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        let result = async {
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .await?;
            let mut written: u64 = 0;
            while let Some(chunk) = body.next().await {
                let chunk = chunk.map_err(|e| TransferError::Interrupted(e.to_string()))?;
                let bytes = chunk.as_ref();
                written += bytes.len() as u64;
                if written > limit {
                    return Err(TransferError::TooLarge { limit });
                }
                file.write_all(bytes).await?;
            }
            file.sync_all().await?;
            Ok(written)
        }
        .await;
        let written = match result {
            Ok(n) => n,
            Err(e) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(e);
            }
        };

        // Claim a free name with hard_link (fails if taken), then drop the temporary name.
        let mut n = 0;
        loop {
            let candidate = if n == 0 {
                name.to_string()
            } else {
                numbered(name, n)
            };
            if candidate.len() > MAX_NAME_BYTES {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(TransferError::BadName("it is too long"));
            }
            match tokio::fs::hard_link(&tmp, self.dir.join(&candidate)).await {
                Ok(()) => {
                    let _ = tokio::fs::remove_file(&tmp).await;
                    let modified_unix = std::time::SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    return Ok(FileEntry {
                        name: candidate,
                        size: written,
                        modified_unix,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 999 => n += 1,
                Err(e) => {
                    let _ = tokio::fs::remove_file(&tmp).await;
                    return Err(e.into());
                }
            }
        }
    }
}

fn unique_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as u64);
    (NEXT.fetch_add(1, Ordering::Relaxed) << 32) ^ nanos
}

/// What a file may be shown as inside the browser. Everything else downloads, so a file
/// from the host can never run as a page on Sidecar's origin.
pub fn inline_type(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "webm" => "video/webm",
        "mp4" | "m4v" => "video/mp4",
        "txt" | "md" | "markdown" | "log" | "csv" => "text/plain; charset=utf-8",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(parts: &[&'static str]) -> impl Stream<Item = Result<&'static [u8], String>> + Unpin {
        futures_util::stream::iter(parts.iter().map(|p| Ok(p.as_bytes())).collect::<Vec<_>>())
    }

    #[test]
    fn names_are_checked() {
        for bad in [
            "",
            ".env",
            "..",
            "../etc/passwd",
            "a/b",
            "a\\b",
            "x\u{0}",
            "tab\there",
            "trailing ",
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        for good in [
            "report.pdf",
            "Screenshot 2026-12-19 at 09.00.png",
            "ünïcødé.txt",
        ] {
            assert!(check_name(good).is_ok(), "{good:?}");
        }
        assert!(check_name(&"a".repeat(201)).is_err());
    }

    #[tokio::test]
    async fn upload_list_and_number_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let store = TransferStore::new(tmp.path(), 1000, 10_000);
        let a = store
            .put("notes.txt", None, chunks(&["hello ", "world"]))
            .await
            .unwrap();
        assert_eq!((a.name.as_str(), a.size), ("notes.txt", 11));
        let b = store.put("notes.txt", None, chunks(&["x"])).await.unwrap();
        assert_eq!(b.name, "notes (1).txt");
        let c = store.put("README", None, chunks(&["x"])).await.unwrap();
        let d = store.put("README", None, chunks(&["x"])).await.unwrap();
        assert_eq!((c.name.as_str(), d.name.as_str()), ("README", "README (1)"));
        assert_eq!(store.list().await.unwrap().len(), 4);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("notes.txt")).unwrap(),
            "hello world"
        );
    }

    #[tokio::test]
    async fn limits_are_enforced_and_leave_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let store = TransferStore::new(tmp.path(), 5, 8);
        assert!(matches!(
            store.put("big.bin", Some(6), chunks(&[])).await,
            Err(TransferError::TooLarge { limit: 5 })
        ));
        assert!(matches!(
            store.put("big.bin", None, chunks(&["abc", "def"])).await,
            Err(TransferError::TooLarge { .. })
        ));
        store.put("a", None, chunks(&["12345"])).await.unwrap();
        // Only 3 bytes of the 8-byte total are left.
        assert!(matches!(
            store.put("b", None, chunks(&["1234"])).await,
            Err(TransferError::TooLarge { limit: 3 })
        ));
        let names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["a".to_string()]);
    }

    #[tokio::test]
    async fn interrupted_upload_is_discarded() {
        let tmp = tempfile::tempdir().unwrap();
        let store = TransferStore::new(tmp.path(), 1000, 1000);
        let body = futures_util::stream::iter(vec![
            Ok::<&[u8], String>(b"part"),
            Err("connection reset".to_string()),
        ]);
        assert!(matches!(
            store.put("x.txt", None, body).await,
            Err(TransferError::Interrupted(_))
        ));
        assert!(store.list().await.unwrap().is_empty());
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn paths_outside_are_refused_and_symlinks_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let store = TransferStore::new(tmp.path().join("t"), 1000, 1000);
        store.prepare().await.unwrap();
        std::fs::write(tmp.path().join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("secret"), tmp.path().join("t/link")).unwrap();
        assert!(matches!(
            store.path_of("../secret").await,
            Err(TransferError::BadName(_))
        ));
        assert!(matches!(
            store.path_of("link").await,
            Err(TransferError::NotFound)
        ));
        assert!(store.list().await.unwrap().is_empty());
    }

    #[test]
    fn only_safe_types_show_inline() {
        assert_eq!(inline_type("a.PDF"), Some("application/pdf"));
        assert_eq!(inline_type("page.html"), None);
        assert_eq!(inline_type("logo.svg"), None);
        assert_eq!(inline_type("noext"), None);
    }
}
