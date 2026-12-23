//! Sync: keeps folders on the Sidecar the same as a folder on a home server or in a cloud.
//!
//! The engine is rclone, a separate program the manager downloads when sync is turned on. This
//! module holds what `sidecar-web` and the manager share or can test without a system: the wire
//! types, the checks on what the owner typed, rclone's configuration and arguments, and what
//! its log means. The manager runs it (`src/syncer.rs`). See docs/sync.md.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::manifest::valid_folder_name;

/// Its place among the add-ons' folders, so no add-on can have this id.
pub const ID: &str = "sync";
/// The Linux account rclone runs under. Made by sidecar-configure; the web app is in its group.
pub const USER: &str = "sidecar-sync";
pub const VERSION: &str = "1.76.1";
/// How often it may sync by itself, in minutes. 0: only when asked.
pub const INTERVALS: &[u32] = &[0, 5, 15, 60, 360];
pub const DEFAULT_INTERVAL: u32 = 15;
/// A file on both sides that proves the right folder is there: without it nothing is synced, so
/// an unplugged disk at the other end can't look like a folder whose files were all deleted.
pub const MARKER: &str = ".sidecar-sync";
pub const MARKER_TEXT: &str =
    "Sidecar keeps this folder in sync and needs this file. Without it, syncing stops.\n";
/// Sign-in pages of clouds send the browser back here, where rclone waits for it.
pub const SIGN_IN_PORT: u16 = 53682;

/// rclone's own build for this processor: address and SHA-256 of its Debian package.
pub fn engine() -> Option<(String, &'static str)> {
    let (arch, sum) = match std::env::consts::ARCH {
        "aarch64" => (
            "arm64",
            "9265560cfed1f2aad3f1db645cc807df1d635e7d0db276343f1f5d3dd94b9163",
        ),
        "x86_64" => (
            "amd64",
            "4518e2fe43af85d241153f03e85e0fc16f52d89c07425fc500cfa23b8b59d108",
        ),
        _ => return None,
    };
    let url = format!(
        "https://github.com/rclone/rclone/releases/download/v{VERSION}/rclone-v{VERSION}-linux-{arch}.deb"
    );
    Some((url, sum))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A folder on a Linux server, over SSH (SFTP).
    Ssh,
    /// A shared folder on Windows or a NAS.
    Smb,
    Nextcloud,
    Onedrive,
    Dropbox,
    Drive,
    /// Amazon S3, or storage that speaks the same language (Backblaze B2, Wasabi, MinIO...).
    S3,
}

impl Kind {
    /// Signs in on a web page of its own.
    pub fn has_sign_in_page(self) -> bool {
        matches!(self, Kind::Onedrive | Kind::Dropbox | Kind::Drive)
    }
    pub fn label(self) -> &'static str {
        match self {
            Kind::Ssh => "SSH server",
            Kind::Smb => "Windows share",
            Kind::Nextcloud => "Nextcloud",
            Kind::Onedrive => "OneDrive",
            Kind::Dropbox => "Dropbox",
            Kind::Drive => "Google Drive",
            Kind::S3 => "S3 storage",
        }
    }
    fn backend(self) -> &'static str {
        match self {
            Kind::Ssh => "sftp",
            Kind::Smb => "smb",
            Kind::Nextcloud => "webdav",
            Kind::Onedrive => "onedrive",
            Kind::Dropbox => "dropbox",
            Kind::Drive => "drive",
            Kind::S3 => "s3",
        }
    }
}

/// What the owner filled in. Fields that don't fit the kind are ignored.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewConnection {
    /// Also the name of its folder in Synced.
    pub name: String,
    pub kind: Kind,
    /// Folder at the other end. For a Windows share the share comes first,
    /// for S3 the bucket.
    pub folder: String,
    /// A hostname or address; for Nextcloud the address of the site. S3: the provider's
    /// endpoint, empty for Amazon.
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    /// S3 only.
    #[serde(default)]
    pub region: String,
    /// S3: the access key ID, with the secret access key as the password.
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
    /// SSH: sign in with the Sidecar's own key instead of a password.
    #[serde(default)]
    pub use_key: bool,
    /// SSH: the server's fingerprint, as the owner saw and accepted it.
    #[serde(default)]
    pub fingerprint: String,
    /// The owner's own app registration. Google Drive needs one.
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    /// Encrypt names and contents before they leave the Sidecar.
    #[serde(default)]
    pub encrypt: bool,
    /// For a folder encrypted before (by this or another Sidecar); empty makes a new key.
    #[serde(default)]
    pub encryption_key: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum SyncRequest {
    Status,
    /// Downloads the engine. Answers at once.
    TurnOn,
    /// Removes the engine. Only without connections.
    TurnOff,
    /// Asks an SSH server who it is.
    CheckServer {
        host: String,
        port: Option<u16>,
    },
    /// Tries the connection and adds it; the first sync follows by itself.
    Connect {
        connection: Box<NewConnection>,
    },
    /// Starts a cloud's sign-in and answers with the page to open.
    SignIn {
        connection: Box<NewConnection>,
    },
    /// The address the browser ended up at after signing in. Then as `Connect`.
    FinishSignIn {
        address: String,
    },
    SyncNow {
        id: String,
        /// Go ahead with a sync that was held because of many deletions.
        #[serde(default)]
        allow_deletions: bool,
    },
    /// Compares both sides afresh. Deletes nothing; of two versions the newer one stays.
    StartOver {
        id: String,
    },
    /// Stops syncing. Never touches the other end.
    Disconnect {
        id: String,
        delete_files: bool,
    },
    /// Erases a folder that a removed connection left behind.
    DeleteLeftover {
        name: String,
    },
    ShowKey {
        id: String,
    },
    SetOptions {
        #[serde(default)]
        every_minutes: Option<u32>,
        #[serde(default)]
        keep_running: Option<bool>,
    },
}

/// For logs: no passwords, keys, addresses or folder names.
impl std::fmt::Display for SyncRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SyncRequest::Status => "status",
            SyncRequest::TurnOn => "turn on",
            SyncRequest::TurnOff => "turn off",
            SyncRequest::CheckServer { .. } => "check a server",
            SyncRequest::Connect { .. } => "connect",
            SyncRequest::SignIn { .. } => "sign in",
            SyncRequest::FinishSignIn { .. } => "finish signing in",
            SyncRequest::SyncNow { .. } => "sync now",
            SyncRequest::StartOver { .. } => "start over",
            SyncRequest::Disconnect { .. } => "disconnect",
            SyncRequest::DeleteLeftover { .. } => "delete a leftover folder",
            SyncRequest::ShowKey { .. } => "show a key",
            SyncRequest::SetOptions { .. } => "set options",
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
pub enum SyncResponse {
    Status(Status),
    Server { fingerprint: String },
    Open { url: String },
    Key { key: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "error")]
pub enum Engine {
    #[default]
    Off,
    Downloading,
    Ready,
    Failed(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Status {
    pub engine: Engine,
    /// The Synced folder is open (the vault is unlocked, or it may stay open).
    pub open: bool,
    /// Why the Synced folder couldn't be opened.
    pub problem: Option<String>,
    pub every_minutes: u32,
    pub keep_running: bool,
    /// On a connection that counts data: it only syncs when asked.
    pub metered: bool,
    /// The Sidecar's own SSH key, to add on a server.
    pub public_key: String,
    pub connections: Vec<Connection>,
    /// Folders whose connection was removed.
    pub leftovers: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Up to date, as of `last_ok`.
    Idle,
    Syncing,
    /// The other end can't be reached right now. Tries again by itself.
    Offline,
    /// Many files disappeared on one side: waits for the owner to say that's right.
    Held,
    /// Needs `StartOver`.
    Unsure,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// The other end in words, such as `karl@home:/srv/sync`.
    pub place: String,
    pub encrypted: bool,
    pub state: State,
    /// What's wrong, or what it's waiting for.
    pub message: Option<String>,
    /// Unix seconds of the last sync that worked.
    pub last_ok: Option<u64>,
    pub files: u64,
    /// Bytes copied by the sync in progress, and how many it has to.
    pub done_bytes: u64,
    pub total_bytes: u64,
    /// Second versions of files that changed on both sides (paths below its folder).
    pub conflicts: Vec<String>,
    pub conflict_count: u64,
}

// ------------------------------------------------------------------ checking what was typed

type Check<T> = Result<T, String>;

/// Text that is safe in rclone's configuration file: one line, nothing it would expand, no
/// quoting it would strip.
fn plain(s: &str, what: &str, max: usize) -> Check<String> {
    let s = s.trim();
    if s.is_empty() {
        return Err(format!("{what} is missing"));
    }
    if s.len() > max {
        return Err(format!("{what} is too long"));
    }
    if s.chars().any(char::is_control) || s.contains(['"', '`']) || s.contains("%(") {
        return Err(format!("{what} has a character that can't be used"));
    }
    Ok(s.into())
}

pub fn check_host(host: &str) -> Check<String> {
    let host = host.trim();
    let ok = !host.is_empty()
        && host.len() <= 253
        && host.starts_with(|c: char| c.is_ascii_alphanumeric() || c == ':')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:_".contains(&b));
    if ok {
        Ok(host.into())
    } else {
        Err("the server's address must be a name or number such as home.lan or 192.168.1.20".into())
    }
}

/// `~/Sync/` and `Sync` are the same folder below the account's home.
fn check_folder(folder: &str, kind: Kind) -> Check<String> {
    let mut f = plain(folder, "the folder", 120)?;
    if let Some(rest) = f.strip_prefix("~/") {
        f = rest.into();
    }
    if kind != Kind::Ssh {
        f = f.replace('\\', "/").trim_start_matches('/').into();
    }
    let f = f.trim_end_matches('/').to_string();
    if f.is_empty() || f == "~" {
        return Err("pick a folder, not everything at the other end".into());
    }
    if f.trim_start_matches('/')
        .split('/')
        .any(|p| p.is_empty() || p == "." || p == ".." || p.trim() != p)
    {
        return Err("that isn't a folder's path".into());
    }
    Ok(f)
}

/// The address of a Nextcloud site, without what the browser adds behind it.
fn check_site(site: &str) -> Check<String> {
    let s = plain(site, "the address", 200)?;
    let s = if s.contains("://") {
        s
    } else {
        format!("https://{s}")
    };
    let bad = || Err("the address should look like https://cloud.example.com".to_string());
    let Some((scheme, rest)) = s.split_once("://") else {
        return bad();
    };
    if !matches!(scheme, "https" | "http") {
        return bad();
    }
    let rest = rest.split("/index.php").next().unwrap_or(rest);
    let rest = rest.split("/apps/").next().unwrap_or(rest);
    let rest = rest.trim_end_matches('/');
    let fine = rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[')
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:_/[]~".contains(&b));
    if fine {
        Ok(format!("{scheme}://{rest}"))
    } else {
        bad()
    }
}

fn check_token(s: &str, what: &str) -> Check<String> {
    let s = s.trim();
    let ok = s.len() <= 200
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b));
    if ok {
        Ok(s.into())
    } else {
        Err(format!("{what} has a character that doesn't belong there"))
    }
}

fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b if b.is_ascii_alphanumeric() || b"-._~@".contains(&b) => char::from(b).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// Encryption keys are 160 random bits as base32, like the vault's recovery key.
pub fn check_key(key: &str) -> Check<String> {
    let k: String = key
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let ok = k.len() == 32
        && k.bytes()
            .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b));
    if ok {
        Ok(k)
    } else {
        Err("that isn't an encryption key: it has 32 letters and digits".into())
    }
}

pub fn new_key(random: [u8; 20]) -> String {
    const DIGITS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity(32);
    for five in random.chunks(5) {
        let n = five.iter().fold(0u64, |n, b| (n << 8) | u64::from(*b));
        for i in (0..8).rev() {
            out.push(DIGITS[(n >> (i * 5)) as usize & 31] as char);
        }
    }
    out
}

/// A connection whose every field was checked.
#[derive(Clone)]
pub struct Checked {
    pub name: String,
    pub kind: Kind,
    /// In words, for the page.
    pub place: String,
    folder: String,
    options: Vec<(&'static str, String)>,
    /// Stored scrambled the way rclone wants it, so the manager has it do that first.
    pub password: String,
    pub encryption_key: Option<String>,
}

impl NewConnection {
    /// `private` is the folder with the Sidecar's SSH key and the known servers.
    pub fn check(
        &self,
        private: &str,
        id: &str,
        new_key: impl FnOnce() -> String,
    ) -> Check<Checked> {
        let kind = self.kind;
        let name = self.name.trim().to_string();
        if !valid_folder_name(&name) {
            return Err(
                "the name can have letters, digits, spaces and dashes, up to 32 of them".into(),
            );
        }
        let folder = check_folder(&self.folder, kind)?;
        let mut options = Vec::new();
        let mut password = String::new();
        let mut account = String::new();
        if !kind.has_sign_in_page() {
            account = plain(&self.user, "the user name", 100)?;
            if !self.use_key || kind != Kind::Ssh {
                password = self.password.clone();
                if password.is_empty()
                    || password.len() > 500
                    || password.contains(['\n', '\r', '\0'])
                {
                    return Err("the password is missing or can't be used".into());
                }
            }
        }
        let place = match kind {
            Kind::Ssh | Kind::Smb => {
                let host = check_host(&self.host)?;
                options.push(("host", host.clone()));
                options.push(("user", account.clone()));
                if let Some(p) = self.port.filter(|p| *p != 0) {
                    options.push(("port", p.to_string()));
                }
                if kind == Kind::Ssh {
                    options.push(("known_hosts_file", format!("{private}/{id}.hosts")));
                    if self.use_key {
                        options.push(("key_file", format!("{private}/id_ed25519")));
                    }
                    // Commands aren't needed, and some accounts may only copy files.
                    options.push(("shell_type", "none".into()));
                    options.push(("disable_hashcheck", "true".into()));
                }
                format!("{account}@{host}:{folder}")
            }
            Kind::Nextcloud => {
                let site = check_site(&self.host)?;
                options.push((
                    "url",
                    format!("{site}/remote.php/dav/files/{}", percent(&account)),
                ));
                options.push(("vendor", "nextcloud".into()));
                options.push(("user", account.clone()));
                format!("{}/{folder}", site.split("://").nth(1).unwrap_or(&site))
            }
            Kind::S3 => {
                let region = check_token(&self.region, "the region")?;
                let site = match self.host.trim() {
                    "" => String::new(),
                    h => check_site(h)?,
                };
                if site.is_empty() && region.is_empty() {
                    return Err("Amazon S3 needs a region, such as us-east-1".into());
                }
                let provider = if site.is_empty() { "AWS" } else { "Other" };
                options.push(("provider", provider.into()));
                options.push(("access_key_id", account.clone()));
                // Unlike passwords, rclone takes this one as it is.
                let secret = plain(&std::mem::take(&mut password), "the secret access key", 200)?;
                options.push(("secret_access_key", secret));
                if !region.is_empty() {
                    options.push(("region", region));
                }
                if !site.is_empty() {
                    options.push(("endpoint", site.clone()));
                }
                // Keys are often allowed to use the bucket, but not to make or look for one.
                options.push(("no_check_bucket", "true".into()));
                // S3 has no folders; this keeps empty ones.
                options.push(("directory_markers", "true".into()));
                let at = site.split("://").nth(1).unwrap_or("Amazon S3");
                format!("{at}/{folder}")
            }
            Kind::Onedrive | Kind::Dropbox | Kind::Drive => {
                let client = check_token(&self.client_id, "the client ID")?;
                let secret = check_token(&self.client_secret, "the client secret")?;
                if client.is_empty() != secret.is_empty() {
                    return Err("the client ID and the client secret go together".into());
                }
                if kind == Kind::Drive {
                    if client.is_empty() {
                        return Err("Google Drive needs your own client ID and secret".into());
                    }
                    options.push(("scope", "drive".into()));
                    // Google's own documents have no file to copy.
                    options.push(("skip_gdocs", "true".into()));
                }
                if !client.is_empty() {
                    options.push(("client_id", client));
                    options.push(("client_secret", secret));
                }
                format!("{}/{folder}", kind.label())
            }
        };
        let encryption_key = match (self.encrypt, self.encryption_key.trim()) {
            (false, _) => None,
            (true, "") => Some(new_key()),
            (true, k) => Some(check_key(k)?),
        };
        Ok(Checked {
            name,
            kind,
            place,
            folder,
            options,
            password,
            encryption_key,
        })
    }
}

/// The remote every sync talks to: the folder at the other end, through encryption if it's on.
/// A short name of its own also keeps the engine's file names short.
pub const REMOTE: &str = "other:";

impl Checked {
    /// rclone's configuration. Both secrets come as rclone's `obscure` printed them.
    pub fn config(&self, password: &str, encryption_key: &str) -> String {
        let mut out = format!("[base]\ntype = {}\n", self.kind.backend());
        for (k, v) in &self.options {
            out.push_str(&format!("{k} = {v}\n"));
        }
        if !password.is_empty() {
            out.push_str(&format!("pass = {password}\n"));
        }
        out.push_str("\n[other]\n");
        if self.encryption_key.is_some() {
            out.push_str(&format!("type = crypt\npassword = {encryption_key}\n"));
        } else {
            out.push_str("type = alias\n");
        }
        out.push_str(&format!("remote = base:{}\n", self.folder));
        out
    }
}

// ----------------------------------------------------------------------- running the engine

/// Left alone on both sides: Sidecar's unfinished uploads, Syncthing's own files (the folder at
/// the other end may be one it shares), and clutter that desktops leave behind.
pub const FILTERS: &str = "\
+ /.sidecar-sync
- .part-*
- .stfolder/**
- .stversions/**
- .stignore
- .syncthing.*
- ~syncthing~*
- .DS_Store
- Thumbs.db
- desktop.ini
- .Trash-*/**
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    AllowDeletions,
    /// The first time, and to start over.
    Fresh,
}

/// Up to a quarter of the files may be deleted in one go. In a small folder a few are fine, but
/// never nearly all of them.
pub fn max_delete_percent(files: u64) -> u64 {
    const FEW: u64 = 10;
    match files {
        0 => 75,
        n => (FEW * 100 / n).clamp(25, 75),
    }
}

/// Arguments for one two-way sync of `local` with the other end.
pub fn sync_args(local: &str, private: &str, id: &str, files: u64, mode: Mode) -> Vec<String> {
    let mut a: Vec<String> = [
        "bisync",
        local,
        REMOTE,
        "--create-empty-src-dirs",
        "--compare=size,modtime",
        // After a cut connection or a restart, carry on where it was.
        "--resilient",
        "--recover",
        "--max-lock=2m",
        // Changed on both sides: the newer one keeps its name, the other stays beside it.
        "--conflict-resolve=newer",
        "--conflict-loser=num",
        "--conflict-suffix=conflict",
        "--suffix-keep-extension",
        "--check-access",
        "--skip-links",
        "--transfers=4",
        "--checkers=8",
        "--stats=2s",
        "--stats-log-level=NOTICE",
        "--use-json-log",
        "--color=NEVER",
    ]
    .map(String::from)
    .to_vec();
    a.push(format!("--check-filename={MARKER}"));
    a.push(format!("--workdir={private}/{id}"));
    a.push(format!("--filters-file={private}/filters.txt"));
    match mode {
        Mode::Normal => a.push(format!("--max-delete={}", max_delete_percent(files))),
        Mode::AllowDeletions => a.push("--force".into()),
        Mode::Fresh => {
            a.push("--resync".into());
            a.push("--resync-mode=newer".into());
        }
    }
    a
}

/// What a run said so far.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Digest {
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub errors: Vec<String>,
}

impl Digest {
    /// Takes in one line of the engine's JSON log.
    pub fn line(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            if !line.trim().is_empty() && self.errors.len() < 50 {
                self.errors.push(line.trim().into());
            }
            return;
        };
        if let Some(s) = v.get("stats") {
            let n = |k: &str| s.get(k).and_then(Value::as_u64).unwrap_or(0);
            self.done_bytes = n("bytes");
            self.total_bytes = n("totalBytes");
            return;
        }
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("").trim();
        let level = v.get("level").and_then(Value::as_str).unwrap_or("");
        let failed =
            matches!(level, "error" | "critical" | "fatal") || msg.starts_with("Failed to");
        if failed && self.errors.len() < 50 {
            self.errors.push(msg.into());
        }
    }

    /// Why it failed, in words the owner can act on.
    pub fn verdict(&self, kind: Kind) -> (State, String) {
        explain(&self.errors.join("\n"), kind)
    }
}

pub fn explain(log: &str, kind: Kind) -> (State, String) {
    let low = log.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
    let other = match kind {
        Kind::Ssh | Kind::Smb | Kind::Nextcloud => "the server",
        k => k.label(),
    };
    let say = |s: State, m: String| (s, m);
    if let Some(line) = log.lines().find(|l| l.contains("too many deletes")) {
        // "too many deletes (>25%, 11054 of 20101) on Path2 ..."
        let count = line
            .split(", ")
            .nth(1)
            .and_then(|r| r.split(')').next())
            .filter(|c| c.len() < 40)
            .unwrap_or("many");
        let (place, other) = if line.contains("on Path1") {
            ("here on Sidecar", "at the other end")
        } else {
            ("at the other end", "here on Sidecar")
        };
        return say(
            State::Held,
            format!("{count} files were deleted {place}. Nothing was deleted {other} yet."),
        );
    }
    if has(&["prior lock file"]) {
        return say(
            State::Offline,
            "The last sync was cut off. It continues in a few minutes.".into(),
        );
    }
    if has(&["key mismatch", "key is unknown", "host key", "knownhosts"]) {
        return say(State::Failed, "The server isn't the one you connected to: its identity changed. If you reinstalled it, remove this connection and add it again. If not, someone may be posing as it.".into());
    }
    // Before the sign-in: a cloud's sign-in can't be renewed while offline.
    if has(&[
        "no such host",
        "connection refused",
        "i/o timeout",
        "deadline exceeded",
        "network is unreachable",
        "no route to host",
        "connection reset",
        "server misbehaving",
        "temporary failure in name resolution",
        "connection lost",
        "tls handshake timeout",
        "network is down",
        "connection timed out",
    ]) {
        return say(State::Offline, format!("Can't reach {other} right now."));
    }
    if has(&[
        "unable to authenticate",
        // keyboard sign-in refused by an SSH server
        "unexpected message type 51",
        "401 unauthorized",
        "403 forbidden",
        "logon is invalid",
        "logon failure",
        "invalid_grant",
        "invalid_client",
        "couldn't fetch token",
        "expired_access_token",
        "access_denied",
        "bad username",
        "account restriction",
        "invalidaccesskeyid",
        "signaturedoesnotmatch",
        "accessdenied",
    ]) {
        return say(
            State::Failed,
            format!("{} refused the sign-in.", capital(other)),
        );
    }
    if has(&["certificate"]) {
        return say(
            State::Failed,
            "The server's certificate isn't trusted, so Sidecar won't send your password to it."
                .into(),
        );
    }
    if has(&["access test failed", "empty current path2"]) {
        return say(State::Failed, "The folder at the other end is empty or isn't the one from before. A disk there may not be connected.".into());
    }
    if has(&["cannot find prior", "must run --resync", "empty prior"]) {
        return say(
            State::Unsure,
            "Sidecar can't tell what changed since the last sync.".into(),
        );
    }
    if has(&[
        "no space left",
        "insufficient storage",
        "quota",
        "insufficient_space",
    ]) {
        return say(
            State::Failed,
            "There's no room left for these files.".into(),
        );
    }
    if has(&[
        "bad network name",
        "share not found",
        "network name cannot be found",
    ]) {
        return say(
            State::Failed,
            "The server has no shared folder by that name.".into(),
        );
    }
    if has(&[
        "permission denied",
        "access is denied",
        "read-only file system",
    ]) {
        return say(
            State::Failed,
            "The account at the other end may not write to that folder.".into(),
        );
    }
    let last = log
        .lines()
        .rev()
        .find(|l| {
            !l.trim().is_empty()
                && !l.contains("Bisync aborted")
                && !l.starts_with("Failed to bisync")
        })
        .unwrap_or("The sync engine stopped without saying why.");
    let short: String = last.chars().take(200).collect();
    say(State::Failed, format!("Syncing failed: {short}"))
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| {
        f.to_uppercase().collect::<String>() + c.as_str()
    })
}

/// A second version of a file: ours (`report.conflict1.docx`), or one that Syncthing at the
/// other end made (`report.sync-conflict-20261223-101500-ABCDEFG.docx`).
pub fn is_conflict(name: &str) -> bool {
    if name.contains(".sync-conflict-") {
        return true;
    }
    name.match_indices(".conflict").any(|(i, m)| {
        let rest = &name[i + m.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && (rest.len() == digits || rest.as_bytes()[digits] == b'.')
    })
}

/// The path and query of the address the browser ended up at after a sign-in, to repeat to the
/// engine on the Sidecar. Refuses any other address.
pub fn sign_in_answer(address: &str) -> Check<String> {
    let a = address.trim();
    let a = a.strip_prefix("http://").unwrap_or(a);
    let rest = ["127.0.0.1:53682/", "localhost:53682/"]
        .iter()
        .find_map(|p| a.strip_prefix(p))
        .ok_or("that isn't the address of the page after signing in. It starts with localhost:53682 or 127.0.0.1:53682")?;
    let rest = rest.split('#').next().unwrap_or(rest);
    let ok = rest.starts_with('?')
        && rest.len() < 8000
        && (rest.contains("code=") || rest.contains("error="))
        && rest.contains("state=")
        && rest.bytes().all(|b| b.is_ascii_graphic());
    if ok {
        Ok(format!("/{rest}"))
    } else {
        Err("part of the address is missing. Copy all of it".into())
    }
}

/// The page to start signing in at, once the engine has said it.
pub fn sign_in_start(line: &str) -> Option<String> {
    let at = line.find("http://127.0.0.1:53682/auth?state=")?;
    let link = line[at..]
        .split(|c: char| c.is_whitespace() || c == '"' || c == '\\')
        .next()?;
    Some(link["http://127.0.0.1:53682".len()..].into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh() -> NewConnection {
        serde_json::from_value(serde_json::json!({
            "name": "Home", "kind": "ssh", "folder": "~/Sync/", "host": "home.lan",
            "user": "karl", "password": "p"
        }))
        .unwrap()
    }
    fn check(c: &NewConnection) -> Check<Checked> {
        c.check("/p", "c1", || "K".into())
    }

    #[test]
    fn ssh_config() {
        let c = check(&ssh()).unwrap();
        assert_eq!(c.place, "karl@home.lan:Sync");
        let text = c.config("SCRAMBLED", "");
        assert!(text.contains("type = sftp\nhost = home.lan\nuser = karl\n"));
        // Without this rclone doesn't check who the server is.
        assert!(text.contains("known_hosts_file = /p/c1.hosts"));
        assert!(text.contains("pass = SCRAMBLED"));
        assert!(text.ends_with("[other]\ntype = alias\nremote = base:Sync\n"));
        let mut k = ssh();
        k.use_key = true;
        k.password.clear();
        k.folder = "/srv/sync".into();
        let text = check(&k).unwrap().config("", "");
        assert!(text.contains("key_file = /p/id_ed25519") && !text.contains("pass ="));
        assert!(text.contains("remote = base:/srv/sync"));
    }

    #[test]
    fn nothing_typed_can_add_a_line_or_leave_the_folder() {
        for change in [
            |c: &mut NewConnection| c.user = "a\nkey_file = /etc/shadow".into(),
            |c: &mut NewConnection| c.user = "%(pass)s".into(),
            |c: &mut NewConnection| c.host = "-oProxyCommand=x".into(),
            |c: &mut NewConnection| c.host = "a b".into(),
            |c: &mut NewConnection| c.folder = "a/../../b".into(),
            |c: &mut NewConnection| c.folder = "/".into(),
            |c: &mut NewConnection| c.folder = "~".into(),
            |c: &mut NewConnection| c.folder = "a\n[x]".into(),
            |c: &mut NewConnection| c.name = "../x".into(),
            |c: &mut NewConnection| c.password.clear(),
        ] {
            let mut c = ssh();
            change(&mut c);
            assert!(check(&c).is_err());
        }
    }

    #[test]
    fn other_kinds() {
        let mut c = ssh();
        c.kind = Kind::Nextcloud;
        c.host = "cloud.example.com/index.php/apps/files".into();
        c.user = "karl e".into();
        let n = check(&c).unwrap();
        assert!(n
            .config("x", "")
            .contains("url = https://cloud.example.com/remote.php/dav/files/karl%20e\n"));
        assert_eq!(n.place, "cloud.example.com/Sync");
        c.kind = Kind::Smb;
        c.host = "nas".into();
        c.folder = "\\Shared\\Docs".into();
        assert!(check(&c)
            .unwrap()
            .config("x", "")
            .contains("base:Shared/Docs"));
        c.kind = Kind::S3;
        c.host.clear();
        c.password = "s3/cr+t".into();
        assert!(check(&c).is_err(), "Amazon needs a region");
        c.region = "us-east-1".into();
        let a = check(&c).unwrap();
        assert!(a.password.is_empty(), "not to be scrambled");
        let text = a.config("", "");
        assert!(text.contains("provider = AWS") && text.contains("secret_access_key = s3/cr+t\n"));
        c.host = "s3.eu-central-003.backblazeb2.com".into();
        let text = check(&c).unwrap().config("", "");
        assert!(text.contains("endpoint = https://s3.eu-central-003.backblazeb2.com\n"));
        c.kind = Kind::Drive;
        assert!(check(&c).is_err(), "Google needs a client ID");
        c.kind = Kind::Dropbox;
        c.encrypt = true;
        let d = check(&c).unwrap();
        assert_eq!(d.encryption_key.as_deref(), Some("K"));
        assert!(d
            .config("", "E")
            .contains("type = crypt\npassword = E\nremote = base:Shared/Docs"));
    }

    #[test]
    fn keys() {
        let k = new_key([0xff; 20]);
        assert_eq!(k, "7".repeat(32));
        assert_eq!(check_key("7777-7777 77777777 7777777777777777").unwrap(), k);
        assert!(check_key("777").is_err());
        assert_eq!(new_key([0; 20]), "A".repeat(32));
    }

    #[test]
    fn deletions() {
        assert_eq!(max_delete_percent(20_000), 25);
        assert_eq!(max_delete_percent(20), 50);
        assert_eq!(max_delete_percent(3), 75);
        let a = sync_args("/l", "/p", "c1", 5, Mode::Normal);
        assert!(a.contains(&"--max-delete=75".into()) && !a.contains(&"--force".into()));
        assert!(sync_args("/l", "/p", "c1", 5, Mode::Fresh).contains(&"--resync".into()));
    }

    #[test]
    fn log_lines() {
        let mut d = Digest::default();
        d.line(r#"{"level":"notice","msg":"x","stats":{"bytes":5,"totalBytes":9}}"#);
        d.line(r#"{"level":"notice","msg":"- Path1 Renaming"}"#);
        d.line(r#"{"level":"error","msg":"too many deletes (>25%, 2 of 5) on Path1 \"local:a/\". Run with --force if desired. Safety abort"}"#);
        assert_eq!((d.done_bytes, d.total_bytes, d.errors.len()), (5, 9, 1));
        let (s, m) = d.verdict(Kind::Ssh);
        assert_eq!(s, State::Held);
        assert!(
            m.starts_with("2 of 5 files were deleted here on Sidecar"),
            "{m}"
        );
        let e = |t: &str| explain(t, Kind::Ssh).0;
        assert_eq!(e("dial tcp: lookup x: no such host"), State::Offline);
        assert_eq!(e("ssh: unable to authenticate"), State::Failed);
        assert_eq!(
            e("cannot find prior Path1 or Path2 listings"),
            State::Unsure
        );
        assert!(explain("Access test failed: x", Kind::Ssh)
            .1
            .contains("disk"));
        assert!(explain("odd\nFailed to bisync: y", Kind::Ssh)
            .1
            .ends_with("odd"));
    }

    #[test]
    fn conflict_names() {
        assert!(is_conflict("report.conflict1.docx") && is_conflict("Makefile.conflict12"));
        assert!(is_conflict("a.sync-conflict-20261223-101500-ABC.txt"));
        assert!(!is_conflict("my.conflict.txt") && !is_conflict("conflict1.txt"));
    }

    #[test]
    fn sign_in_addresses() {
        let a = "http://localhost:53682/?state=abc&code=4/0Ab%20c#x";
        assert_eq!(sign_in_answer(a).unwrap(), "/?state=abc&code=4/0Ab%20c");
        assert!(sign_in_answer("127.0.0.1:53682/?state=a&code=b").is_ok());
        for bad in [
            "http://evil.example/?state=a&code=b",
            "http://127.0.0.1:53682/auth?state=a&code=b",
            "http://localhost:53682/?state=a",
            "http://localhost:53682/?state=a&code=b\r\nHost: x",
        ] {
            assert!(sign_in_answer(bad).is_err(), "{bad}");
        }
        let line = r#"please go to the following link: http://127.0.0.1:53682/auth?state=x_-1"}"#;
        assert_eq!(sign_in_start(line).unwrap(), "/auth?state=x_-1");
    }
}
