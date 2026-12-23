//! The vault: Sidecar's encrypted storage for its own apps' data.
//!
//! - A random 256-bit data key encrypts every file (XChaCha20-Poly1305, random 192-bit nonce).
//! - The data key is stored wrapped twice, each time by a key derived with Argon2id: once from
//!   the passphrase (by default the account password, chosen at setup) and once from a random
//!   recovery key the owner saves. Changing the passphrase only re-wraps the data key, and the
//!   recovery key can set a new passphrase after a forgotten password or an account reset.
//! - Each file's relative path is authenticated as associated data, so files can't be swapped
//!   or renamed without detection.
//! - The data key lives only in memory while the vault is unlocked. Locking (by hand, after
//!   idle time, or on restart) drops and zeroes it.
//!
//! On-disk layout under the data directory:
//!   vault.json          KDF parameters, mode, and the passphrase and recovery slots
//!                       (salt + wrapped data key each)
//!   <app>/<name>.enc    "SCV1" || nonce(24) || ciphertext+tag

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"SCV1";
const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;
const WRAP_AAD: &[u8] = b"sidecar-vault-key-v1";
const RECOVERY_AAD: &[u8] = b"sidecar-vault-recovery-v1";
/// Recovery keys: 160 random bits as 32 base32 characters, shown in groups of four.
const RECOVERY_BYTES: usize = 20;
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
pub const MIN_PASSPHRASE_CHARS: usize = 12;

/// Argon2id cost. 64 MiB / 3 passes / 2 lanes takes well under a second on a Pi 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        KdfParams {
            memory_kib: 64 * 1024,
            iterations: 3,
            parallelism: 2,
        }
    }
}

/// What unlocks the vault day to day. Both work the same way (an Argon2id key wraps the data
/// key); the mode only decides what the unlock screen asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultMode {
    /// The same password the owner signs in with (chosen at first-boot setup).
    Account,
    /// A separate vault passphrase.
    Separate,
}

/// One way to unwrap the data key: a salt and the wrapped key (nonce || ciphertext), base64.
#[derive(Clone, Serialize, Deserialize)]
struct Slot {
    salt: String,
    wrapped_key: String,
}

/// vault.json. Version 1 had a single passphrase slot inline (`salt`, `wrapped_key`);
/// version 2 has a passphrase slot, an optional recovery-key slot and the mode.
#[derive(Serialize, Deserialize)]
struct VaultFile {
    version: u32,
    kdf: String,
    params: KdfParams,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<VaultMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    passphrase: Option<Slot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<Slot>,
    // Version 1 fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    salt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wrapped_key: Option<String>,
}

/// vault.json, whatever version it was written in.
struct Header {
    params: KdfParams,
    mode: VaultMode,
    passphrase: Slot,
    recovery: Option<Slot>,
}

impl Header {
    fn from_file(f: VaultFile) -> Result<Header> {
        if f.kdf != "argon2id" {
            bail!("unsupported vault key derivation {:?}", f.kdf);
        }
        match f.version {
            1 => Ok(Header {
                params: f.params,
                mode: VaultMode::Separate,
                passphrase: Slot {
                    salt: f.salt.context("vault file has no salt")?,
                    wrapped_key: f.wrapped_key.context("vault file has no key")?,
                },
                recovery: None,
            }),
            2 => Ok(Header {
                params: f.params,
                mode: f.mode.unwrap_or(VaultMode::Separate),
                passphrase: f.passphrase.context("vault file has no passphrase slot")?,
                recovery: f.recovery,
            }),
            v => bail!("unsupported vault format version {v}"),
        }
    }

    fn to_file(&self) -> VaultFile {
        VaultFile {
            version: 2,
            kdf: "argon2id".into(),
            params: self.params,
            mode: Some(self.mode),
            passphrase: Some(self.passphrase.clone()),
            recovery: self.recovery.clone(),
            salt: None,
            wrapped_key: None,
        }
    }
}

/// Facts about the vault that are safe to show before it's unlocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VaultInfo {
    pub mode: VaultMode,
    pub has_recovery_key: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultState {
    Uninitialized,
    Locked,
    Unlocked,
}

#[derive(Debug)]
pub enum UnlockError {
    WrongPassphrase,
    /// The recovery key is mistyped (wrong length or characters) or doesn't match.
    WrongRecoveryKey,
    /// The vault has no recovery key.
    NoRecoveryKey,
    /// The new passphrase isn't acceptable.
    Invalid(String),
    /// Too many wrong attempts; try again after this long.
    Throttled(Duration),
    Other(anyhow::Error),
}

struct Inner {
    key: Option<Zeroizing<[u8; KEY_LEN]>>,
    last_used: Instant,
    failures: u32,
    locked_out_until: Option<Instant>,
}

pub struct Vault {
    dir: PathBuf,
    params: KdfParams,
    idle_timeout: Duration,
    inner: Mutex<Inner>,
    /// Bumped every time the key is dropped, so long-lived work (remote sessions) can end
    /// when the vault locks.
    locks: tokio::sync::watch::Sender<u64>,
    /// Bumped every time the vault opens.
    unlocks: tokio::sync::watch::Sender<u64>,
}

/// After this many wrong passphrases in a row, refuse attempts for [`LOCKOUT`].
const MAX_FAILURES: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(300);

impl Vault {
    pub fn new(dir: impl Into<PathBuf>, params: KdfParams, idle_timeout: Duration) -> Self {
        Vault {
            dir: dir.into(),
            params,
            idle_timeout,
            inner: Mutex::new(Inner {
                key: None,
                last_used: Instant::now(),
                failures: 0,
                locked_out_until: None,
            }),
            locks: tokio::sync::watch::Sender::new(0),
            unlocks: tokio::sync::watch::Sender::new(0),
        }
    }

    /// Changes every time the vault locks (by hand, on unplug or when idle).
    pub fn lock_events(&self) -> tokio::sync::watch::Receiver<u64> {
        self.locks.subscribe()
    }

    /// Changes every time the vault opens.
    pub fn unlock_events(&self) -> tokio::sync::watch::Receiver<u64> {
        self.unlocks.subscribe()
    }

    /// The key for add-on folders while the vault is unlocked. Doesn't count as use, so
    /// keeping add-ons in step never keeps the vault open.
    pub fn addon_key(&self) -> Option<Zeroizing<String>> {
        self.expire_if_idle();
        let inner = self.inner.lock().unwrap();
        inner.key.as_deref().map(sidecar_addons::key_for_manager)
    }

    /// Unlocked right now. Unlike [`Vault::state`] this doesn't count as use.
    pub fn is_unlocked(&self) -> bool {
        self.expire_if_idle();
        self.inner.lock().unwrap().key.is_some()
    }

    /// Counts as use for the idle timer, without reading anything. Remote sessions call it
    /// while the person types, so a long SSH session doesn't lock the vault under them.
    pub fn touch(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.key.is_some() {
            inner.last_used = Instant::now();
        }
    }

    pub fn idle_timeout(&self) -> Duration {
        self.idle_timeout
    }

    fn vault_file(&self) -> PathBuf {
        self.dir.join("vault.json")
    }

    pub fn state(&self) -> VaultState {
        self.expire_if_idle();
        if self.inner.lock().unwrap().key.is_some() {
            VaultState::Unlocked
        } else if self.vault_file().exists() {
            VaultState::Locked
        } else {
            VaultState::Uninitialized
        }
    }

    fn load(&self) -> Result<Header> {
        let raw = std::fs::read(self.vault_file()).context("reading the vault file")?;
        let file: VaultFile = serde_json::from_slice(&raw).context("vault file is damaged")?;
        Header::from_file(file)
    }

    fn save(&self, header: &Header) -> Result<()> {
        write_atomic(
            &self.vault_file(),
            &serde_json::to_vec_pretty(&header.to_file())?,
        )
    }

    /// Mode and recovery-key presence, or `None` before the vault exists.
    pub fn info(&self) -> Option<VaultInfo> {
        let h = self.load().ok()?;
        Some(VaultInfo {
            mode: h.mode,
            has_recovery_key: h.recovery.is_some(),
        })
    }

    /// Creates the vault with a new random data key and a recovery key, and leaves it
    /// unlocked. Returns the recovery key, formatted for people; it is never stored.
    pub fn setup(&self, passphrase: &str, mode: VaultMode) -> Result<String> {
        check_passphrase(passphrase)?;
        if self.vault_file().exists() {
            bail!("the vault already exists");
        }
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;

        let mut data_key = Zeroizing::new([0u8; KEY_LEN]);
        random(&mut data_key[..])?;
        let recovery_key = new_recovery_key()?;
        let header = Header {
            params: self.params,
            mode,
            passphrase: make_slot(passphrase, &data_key, WRAP_AAD, self.params)?,
            recovery: Some(make_slot(
                &normalize_recovery_key(&recovery_key).expect("own format"),
                &data_key,
                RECOVERY_AAD,
                self.params,
            )?),
        };
        self.save(&header)?;

        let mut inner = self.inner.lock().unwrap();
        inner.key = Some(data_key);
        inner.last_used = Instant::now();
        drop(inner);
        self.unlocks.send_modify(|n| *n += 1);
        Ok(recovery_key)
    }

    fn check_throttle(&self) -> std::result::Result<(), UnlockError> {
        let inner = self.inner.lock().unwrap();
        if let Some(until) = inner.locked_out_until {
            let now = Instant::now();
            if now < until {
                return Err(UnlockError::Throttled(until - now));
            }
        }
        Ok(())
    }

    fn record_failure(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.failures += 1;
        if inner.failures >= MAX_FAILURES {
            inner.failures = 0;
            inner.locked_out_until = Some(Instant::now() + LOCKOUT);
        }
    }

    fn set_unlocked(&self, key: Zeroizing<[u8; KEY_LEN]>) {
        let mut inner = self.inner.lock().unwrap();
        inner.key = Some(key);
        inner.last_used = Instant::now();
        inner.failures = 0;
        inner.locked_out_until = None;
        drop(inner);
        self.unlocks.send_modify(|n| *n += 1);
    }

    pub fn unlock(&self, passphrase: &str) -> std::result::Result<(), UnlockError> {
        self.check_throttle()?;
        let header = self.load().map_err(UnlockError::Other)?;
        match open_slot(&header.passphrase, passphrase, WRAP_AAD, header.params)
            .map_err(UnlockError::Other)?
        {
            Some(key) => {
                self.set_unlocked(key);
                Ok(())
            }
            None => {
                self.record_failure();
                Err(UnlockError::WrongPassphrase)
            }
        }
    }

    /// Unlocks with the recovery key and replaces the passphrase with a new one, for when the
    /// passphrase is forgotten or the account was reset. The recovery key stays the same.
    pub fn recover(
        &self,
        recovery_key: &str,
        new_passphrase: &str,
    ) -> std::result::Result<(), UnlockError> {
        self.check_throttle()?;
        check_passphrase(new_passphrase).map_err(|e| UnlockError::Invalid(e.to_string()))?;
        let mut header = self.load().map_err(UnlockError::Other)?;
        let Some(slot) = header.recovery.clone() else {
            return Err(UnlockError::NoRecoveryKey);
        };
        let Some(normalized) = normalize_recovery_key(recovery_key) else {
            return Err(UnlockError::WrongRecoveryKey);
        };
        let Some(key) = open_slot(&slot, &normalized, RECOVERY_AAD, header.params)
            .map_err(UnlockError::Other)?
        else {
            self.record_failure();
            return Err(UnlockError::WrongRecoveryKey);
        };
        header.passphrase =
            make_slot(new_passphrase, &key, WRAP_AAD, header.params).map_err(UnlockError::Other)?;
        self.save(&header).map_err(UnlockError::Other)?;
        self.set_unlocked(key);
        Ok(())
    }

    /// Makes a new recovery key, replacing any old one. Needs the vault unlocked.
    pub fn new_recovery_key(&self) -> Result<String, VaultError> {
        let key = self.key()?;
        let mut header = self.load()?;
        let recovery_key = new_recovery_key()?;
        header.recovery = Some(make_slot(
            &normalize_recovery_key(&recovery_key).expect("own format"),
            &key,
            RECOVERY_AAD,
            header.params,
        )?);
        self.save(&header)?;
        Ok(recovery_key)
    }

    pub fn lock(&self) {
        let had_key = self.inner.lock().unwrap().key.take().is_some();
        if had_key {
            self.locks.send_modify(|n| *n += 1);
        }
    }

    /// Locks the vault if it has been idle longer than the timeout. Called on every access
    /// and from a background timer.
    pub fn expire_if_idle(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.key.is_some() && inner.last_used.elapsed() > self.idle_timeout {
            inner.key = None;
            drop(inner);
            self.locks.send_modify(|n| *n += 1);
            tracing::info!("vault locked after {:?} idle", self.idle_timeout);
        }
    }

    fn key(&self) -> Result<Zeroizing<[u8; KEY_LEN]>, Locked> {
        self.expire_if_idle();
        let mut inner = self.inner.lock().unwrap();
        inner.last_used = Instant::now();
        inner.key.clone().ok_or(Locked)
    }

    /// Path of a file inside the vault. `app` and `name` must be simple names.
    fn path_for(&self, app: &str, name: &str) -> Result<(PathBuf, String)> {
        if !is_safe_name(app) || !is_safe_name(name) {
            bail!("invalid file name");
        }
        let rel = format!("{app}/{name}.enc");
        Ok((self.dir.join(&rel), rel))
    }

    pub fn write(&self, app: &str, name: &str, plaintext: &[u8]) -> Result<(), VaultError> {
        let key = self.key()?;
        let (path, rel) = self.path_for(app, name)?;
        let sealed = seal(&key, plaintext, rel.as_bytes())?;
        let mut out = Vec::with_capacity(MAGIC.len() + sealed.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&sealed);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(anyhow::Error::from)?;
        }
        write_atomic(&path, &out)?;
        Ok(())
    }

    /// Reads and decrypts a file. `Ok(None)` if it doesn't exist.
    pub fn read(&self, app: &str, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, VaultError> {
        let key = self.key()?;
        let (path, rel) = self.path_for(app, name)?;
        let raw = match std::fs::read(&path) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow::Error::from(e).into()),
        };
        let body = raw
            .strip_prefix(MAGIC.as_slice())
            .ok_or_else(|| anyhow!("{rel} is not a vault file"))?;
        let plain = open(&key, body, rel.as_bytes())
            .map_err(|_| anyhow!("{rel} failed its integrity check"))?;
        Ok(Some(plain))
    }

    pub fn delete(&self, app: &str, name: &str) -> Result<bool, VaultError> {
        self.key()?;
        let (path, _) = self.path_for(app, name)?;
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(anyhow::Error::from(e).into()),
        }
    }

    /// Names (without `.enc`) of the files an app has stored.
    pub fn list(&self, app: &str) -> Result<Vec<String>, VaultError> {
        self.key()?;
        if !is_safe_name(app) {
            return Err(anyhow!("invalid app name").into());
        }
        let dir = self.dir.join(app);
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(anyhow::Error::from(e).into()),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(anyhow::Error::from)?;
            let file_name = entry.file_name();
            if let Some(name) = file_name.to_str().and_then(|n| n.strip_suffix(".enc")) {
                if is_safe_name(name) {
                    names.push(name.to_string());
                }
            }
        }
        names.sort();
        Ok(names)
    }

    /// Path of a large file and the name its chunks are bound to.
    fn blob_path(&self, app: &str, name: &str) -> Result<(PathBuf, String)> {
        if !is_safe_name(app) || !is_safe_name(name) {
            bail!("invalid file name");
        }
        let rel = format!("{app}/{name}{BLOB_EXT}");
        Ok((self.dir.join(&rel), rel))
    }

    /// Starts encrypting a large file in chunks. Takes a copy of the data key, so a file
    /// that is being written when the vault locks still finishes.
    pub fn blob_sealer(&self, app: &str, name: &str) -> Result<(PathBuf, BlobSealer), VaultError> {
        let key = self.key()?;
        let (path, rel) = self.blob_path(app, name)?;
        let mut prefix = [0u8; STREAM_PREFIX_LEN];
        random(&mut prefix)?;
        Ok((
            path,
            BlobSealer {
                cipher: cipher(&key),
                prefix,
                counter: 0,
                aad: rel.into_bytes(),
                finished: false,
            },
        ))
    }

    /// Starts decrypting a large file written by [`Vault::blob_sealer`].
    pub fn blob_opener(&self, app: &str, name: &str) -> Result<(PathBuf, BlobOpener), VaultError> {
        let key = self.key()?;
        let (path, rel) = self.blob_path(app, name)?;
        Ok((
            path,
            BlobOpener {
                cipher: cipher(&key),
                prefix: None,
                counter: 0,
                aad: rel.into_bytes(),
                finished: false,
            },
        ))
    }
}

// ------------------------------------------------------------------ large files
//
// Files too big to hold in memory are encrypted in chunks (the STREAM construction):
//
//   "SCF1" || prefix(19) || chunk_0 || chunk_1 || ... || chunk_n
//   chunk_i = XChaCha20-Poly1305(data key, nonce = prefix || i (u32 BE) || last (u8),
//                                aad = "<app>/<name>.scf", plaintext_i)
//
// Every chunk but the last holds exactly STREAM_CHUNK bytes of plaintext; the last holds
// fewer (possibly none). The counter stops chunks being reordered, the last flag stops the
// file being cut short, and the name in the AAD stops files being swapped.

/// Plaintext bytes per chunk.
pub const STREAM_CHUNK: usize = 64 * 1024;
/// Ciphertext bytes of a full chunk.
pub const STREAM_SEALED_CHUNK: usize = STREAM_CHUNK + 16;
const STREAM_MAGIC: &[u8; 4] = b"SCF1";
const STREAM_PREFIX_LEN: usize = 19;
/// Bytes before the first chunk.
pub const STREAM_HEADER_LEN: usize = STREAM_MAGIC.len() + STREAM_PREFIX_LEN;
pub const BLOB_EXT: &str = ".scf";

fn stream_nonce(prefix: &[u8; STREAM_PREFIX_LEN], counter: u32, last: bool) -> XNonce {
    let mut n = [0u8; NONCE_LEN];
    n[..STREAM_PREFIX_LEN].copy_from_slice(prefix);
    n[STREAM_PREFIX_LEN..STREAM_PREFIX_LEN + 4].copy_from_slice(&counter.to_be_bytes());
    n[NONCE_LEN - 1] = u8::from(last);
    XNonce::from(n)
}

/// Encrypts one large file, chunk by chunk.
pub struct BlobSealer {
    cipher: XChaCha20Poly1305,
    prefix: [u8; STREAM_PREFIX_LEN],
    counter: u32,
    aad: Vec<u8>,
    finished: bool,
}

impl BlobSealer {
    /// The bytes that start the file.
    pub fn header(&self) -> Vec<u8> {
        let mut h = Vec::with_capacity(STREAM_HEADER_LEN);
        h.extend_from_slice(STREAM_MAGIC);
        h.extend_from_slice(&self.prefix);
        h
    }

    /// Seals the next chunk. All but the last must be exactly [`STREAM_CHUNK`] bytes and
    /// the last must be shorter.
    pub fn seal(&mut self, chunk: &[u8], last: bool) -> Result<Vec<u8>> {
        if self.finished {
            bail!("file already finished");
        }
        if (last && chunk.len() >= STREAM_CHUNK) || (!last && chunk.len() != STREAM_CHUNK) {
            bail!("wrong chunk size");
        }
        let nonce = stream_nonce(&self.prefix, self.counter, last);
        let out = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: chunk,
                    aad: &self.aad,
                },
            )
            .map_err(|_| anyhow!("encryption failed"))?;
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or_else(|| anyhow!("file too large"))?;
        self.finished = last;
        Ok(out)
    }
}

/// Decrypts one large file, chunk by chunk.
pub struct BlobOpener {
    cipher: XChaCha20Poly1305,
    prefix: Option<[u8; STREAM_PREFIX_LEN]>,
    counter: u32,
    aad: Vec<u8>,
    finished: bool,
}

impl BlobOpener {
    /// Reads the file's first [`STREAM_HEADER_LEN`] bytes.
    pub fn read_header(&mut self, header: &[u8]) -> Result<()> {
        let rest = header
            .strip_prefix(STREAM_MAGIC.as_slice())
            .ok_or_else(|| anyhow!("not a Sidecar file"))?;
        self.prefix = Some(
            rest.try_into()
                .map_err(|_| anyhow!("file header is damaged"))?,
        );
        Ok(())
    }

    /// Goes to chunk `n`, to read part of a file. Each chunk still proves itself, but only
    /// reading to the end shows that the file wasn't cut short.
    pub fn skip_to(&mut self, n: u32) {
        self.counter = n;
    }

    /// Opens the next chunk. A full-size chunk ([`STREAM_SEALED_CHUNK`] bytes) is never the
    /// last; anything shorter is. Fails if the chunk was altered, moved or swapped.
    pub fn open(&mut self, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let prefix = self.prefix.as_ref().ok_or_else(|| anyhow!("no header"))?;
        if self.finished {
            bail!("data after the end of the file");
        }
        let last = sealed.len() < STREAM_SEALED_CHUNK;
        let nonce = stream_nonce(prefix, self.counter, last);
        let plain = self
            .cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: sealed,
                    aad: &self.aad,
                },
            )
            .map_err(|_| anyhow!("the file failed its integrity check"))?;
        self.counter = self.counter.wrapping_add(1);
        self.finished = last;
        Ok(Zeroizing::new(plain))
    }

    /// True once the last chunk has been opened. A file that ends before this was cut short.
    pub fn finished(&self) -> bool {
        self.finished
    }
}

/// The vault is locked.
#[derive(Debug)]
pub struct Locked;

#[derive(Debug)]
pub enum VaultError {
    Locked,
    Other(anyhow::Error),
}

impl From<Locked> for VaultError {
    fn from(_: Locked) -> Self {
        VaultError::Locked
    }
}

impl From<anyhow::Error> for VaultError {
    fn from(e: anyhow::Error) -> Self {
        VaultError::Other(e)
    }
}

pub fn check_passphrase(p: &str) -> Result<()> {
    if p.chars().count() < MIN_PASSPHRASE_CHARS {
        bail!("use at least {MIN_PASSPHRASE_CHARS} characters");
    }
    if p.len() > 1024 {
        bail!("that passphrase is too long");
    }
    Ok(())
}

/// Lowercase letters, digits, `-` and `_`, 1-64 characters.
pub fn is_safe_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn random(buf: &mut [u8]) -> Result<()> {
    getrandom::fill(buf).map_err(|e| anyhow!("no secure randomness available: {e}"))
}

/// A random identifier for a new file: 16 lowercase hex characters.
pub fn new_id() -> Result<String> {
    let mut b = [0u8; 8];
    random(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn make_slot(secret: &str, data_key: &[u8; KEY_LEN], aad: &[u8], p: KdfParams) -> Result<Slot> {
    let mut salt = [0u8; 16];
    random(&mut salt)?;
    let kek = derive_key(secret, &salt, p)?;
    Ok(Slot {
        salt: B64.encode(salt),
        wrapped_key: B64.encode(seal(&kek, data_key, aad)?),
    })
}

/// `Ok(None)` when the secret is wrong.
fn open_slot(
    slot: &Slot,
    secret: &str,
    aad: &[u8],
    p: KdfParams,
) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>> {
    let salt = B64.decode(&slot.salt).context("vault salt")?;
    let wrapped = B64.decode(&slot.wrapped_key).context("vault key")?;
    let kek = derive_key(secret, &salt, p)?;
    match open(&kek, &wrapped, aad) {
        Ok(plain) if plain.len() == KEY_LEN => {
            let mut key = Zeroizing::new([0u8; KEY_LEN]);
            key.copy_from_slice(&plain);
            Ok(Some(key))
        }
        _ => Ok(None),
    }
}

/// A new recovery key like `ABCD-EFGH-…` (8 groups of 4).
fn new_recovery_key() -> Result<String> {
    let mut bytes = Zeroizing::new([0u8; RECOVERY_BYTES]);
    random(&mut bytes[..])?;
    let mut bits: u64 = 0;
    let mut nbits = 0;
    let mut chars = String::with_capacity(40);
    for &b in bytes.iter() {
        bits = (bits << 8) | u64::from(b);
        nbits += 8;
        while nbits >= 5 {
            nbits -= 5;
            if !chars.is_empty() && chars.len() % 5 == 4 {
                chars.push('-');
            }
            chars.push(BASE32[((bits >> nbits) & 31) as usize] as char);
        }
    }
    Ok(chars)
}

/// Accepts a recovery key the way people type it back: any case, with or without dashes
/// and spaces, and with 0/1/8 for O/I/B. `None` if it can't be one.
pub fn normalize_recovery_key(input: &str) -> Option<String> {
    let mut out = String::with_capacity(32);
    for c in input.chars() {
        let c = match c.to_ascii_uppercase() {
            '-' | ' ' | '\t' => continue,
            '0' => 'O',
            '1' => 'I',
            '8' => 'B',
            c => c,
        };
        if !c.is_ascii() || !BASE32.contains(&(c as u8)) {
            return None;
        }
        out.push(c);
    }
    (out.len() == RECOVERY_BYTES * 8 / 5).then_some(out)
}

fn derive_key(passphrase: &str, salt: &[u8], p: KdfParams) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    let params = Params::new(p.memory_kib, p.iterations, p.parallelism, Some(KEY_LEN))
        .map_err(|e| anyhow!("bad KDF parameters: {e}"))?;
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, &mut out[..])
        .map_err(|e| anyhow!("key derivation failed: {e}"))?;
    Ok(out)
}

fn cipher(key: &[u8; KEY_LEN]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new_from_slice(key).expect("32-byte key")
}

/// nonce || ciphertext+tag
fn seal(key: &[u8; KEY_LEN], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    random(&mut nonce)?;
    let ct = cipher(key)
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| anyhow!("encryption failed"))?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

fn open(key: &[u8; KEY_LEN], sealed: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if sealed.len() < NONCE_LEN + 16 {
        bail!("too short");
    }
    let (nonce, ct) = sealed.split_at(NONCE_LEN);
    let nonce: [u8; NONCE_LEN] = nonce.try_into().expect("length checked");
    let plain = cipher(key)
        .decrypt(&XNonce::from(nonce), Payload { msg: ct, aad })
        .map_err(|_| anyhow!("authentication failed"))?;
    Ok(Zeroizing::new(plain))
}

/// Writes to a temporary file, syncs it, then renames it over the target, so a power cut
/// leaves either the old or the new file, never half of one.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().context("path has no parent")?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        new_id()?
    ));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("creating {}", tmp.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cheap KDF settings so tests run fast.
    fn fast() -> KdfParams {
        KdfParams {
            memory_kib: 1024,
            iterations: 1,
            parallelism: 1,
        }
    }

    fn vault(dir: &Path) -> Vault {
        Vault::new(dir, fast(), Duration::from_secs(600))
    }

    fn seal_all(v: &Vault, name: &str, data: &[u8]) -> Vec<u8> {
        let (_, mut s) = v.blob_sealer("files", name).unwrap();
        let mut out = s.header();
        let mut chunks = data.chunks(STREAM_CHUNK).peekable();
        let mut sealed_last = false;
        while let Some(c) = chunks.next() {
            if c.len() == STREAM_CHUNK {
                out.extend(s.seal(c, false).unwrap());
            } else {
                assert!(chunks.peek().is_none());
                out.extend(s.seal(c, true).unwrap());
                sealed_last = true;
            }
        }
        if !sealed_last {
            out.extend(s.seal(&[], true).unwrap());
        }
        out
    }

    fn open_all(v: &Vault, name: &str, file: &[u8]) -> Result<Vec<u8>> {
        let (_, mut o) = v.blob_opener("files", name).unwrap();
        if file.len() < STREAM_HEADER_LEN {
            bail!("short");
        }
        o.read_header(&file[..STREAM_HEADER_LEN])?;
        let mut out = Vec::new();
        for c in file[STREAM_HEADER_LEN..].chunks(STREAM_SEALED_CHUNK) {
            out.extend_from_slice(&o.open(c)?);
        }
        if !o.finished() {
            bail!("cut short");
        }
        Ok(out)
    }

    #[test]
    fn large_files_round_trip_and_detect_tampering() {
        let tmp = tempfile::tempdir().unwrap();
        let v = vault(tmp.path());
        v.setup("correct horse battery", VaultMode::Separate)
            .unwrap();
        for len in [0, 1, STREAM_CHUNK - 1, STREAM_CHUNK, STREAM_CHUNK * 2 + 7] {
            let data: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
            let file = seal_all(&v, "abc", &data);
            assert_eq!(open_all(&v, "abc", &file).unwrap(), data, "len {len}");
        }
        let data = vec![9u8; STREAM_CHUNK * 2 + 10];
        let file = seal_all(&v, "abc", &data);
        // Bound to its name.
        assert!(open_all(&v, "other", &file).is_err());
        // Cut short at a chunk boundary.
        assert!(open_all(&v, "abc", &file[..STREAM_HEADER_LEN + STREAM_SEALED_CHUNK]).is_err());
        // Chunks swapped.
        let mut swapped = file.clone();
        let (a, b) = (STREAM_HEADER_LEN, STREAM_HEADER_LEN + STREAM_SEALED_CHUNK);
        let first = file[a..b].to_vec();
        swapped.copy_within(b..b + STREAM_SEALED_CHUNK, a);
        swapped[b..b + STREAM_SEALED_CHUNK].copy_from_slice(&first);
        assert!(open_all(&v, "abc", &swapped).is_err());
        // A flipped bit.
        let mut flipped = file.clone();
        flipped[STREAM_HEADER_LEN + 5] ^= 1;
        assert!(open_all(&v, "abc", &flipped).is_err());
        // Locked vault: no sealer.
        v.lock();
        assert!(matches!(
            v.blob_sealer("files", "x"),
            Err(VaultError::Locked)
        ));
    }

    #[test]
    fn setup_unlock_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let v = vault(tmp.path());
        assert_eq!(v.state(), VaultState::Uninitialized);
        assert!(v.setup("short", VaultMode::Separate).is_err());
        v.setup("correct horse battery", VaultMode::Separate)
            .unwrap();
        assert_eq!(v.state(), VaultState::Unlocked);
        v.write("notes", "abc", b"hello").unwrap();
        v.lock();
        assert_eq!(v.state(), VaultState::Locked);
        assert!(matches!(v.read("notes", "abc"), Err(VaultError::Locked)));

        // A fresh process (new Vault) must unlock with the passphrase.
        let v = vault(tmp.path());
        assert!(matches!(
            v.unlock("wrong passphrase!"),
            Err(UnlockError::WrongPassphrase)
        ));
        v.unlock("correct horse battery").unwrap();
        assert_eq!(&v.read("notes", "abc").unwrap().unwrap()[..], b"hello");
        assert_eq!(v.list("notes").unwrap(), vec!["abc"]);
        assert!(v.delete("notes", "abc").unwrap());
        assert!(v.read("notes", "abc").unwrap().is_none());
    }

    #[test]
    fn files_are_encrypted_and_bound_to_their_name() {
        let tmp = tempfile::tempdir().unwrap();
        let v = vault(tmp.path());
        v.setup("correct horse battery", VaultMode::Separate)
            .unwrap();
        v.write("notes", "a", b"secret plans").unwrap();
        v.write("notes", "b", b"other").unwrap();
        let raw = std::fs::read(tmp.path().join("notes/a.enc")).unwrap();
        assert!(!raw.windows(6).any(|w| w == b"secret"));

        // Swapping two files is detected.
        std::fs::copy(
            tmp.path().join("notes/a.enc"),
            tmp.path().join("notes/b.enc"),
        )
        .unwrap();
        assert!(v.read("notes", "b").is_err());

        // Flipping a byte is detected.
        let mut bad = raw.clone();
        *bad.last_mut().unwrap() ^= 1;
        std::fs::write(tmp.path().join("notes/a.enc"), bad).unwrap();
        assert!(v.read("notes", "a").is_err());
    }

    #[test]
    fn rejects_unsafe_names() {
        let tmp = tempfile::tempdir().unwrap();
        let v = vault(tmp.path());
        v.setup("correct horse battery", VaultMode::Separate)
            .unwrap();
        for bad in ["../x", "a/b", "", "A", "x.enc", &"a".repeat(65)] {
            assert!(v.write("notes", bad, b"x").is_err(), "{bad:?}");
        }
        assert!(v.write("..", "x", b"x").is_err());
    }

    #[test]
    fn locks_after_idle() {
        let tmp = tempfile::tempdir().unwrap();
        let v = Vault::new(tmp.path(), fast(), Duration::from_millis(50));
        v.setup("correct horse battery", VaultMode::Separate)
            .unwrap();
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(v.state(), VaultState::Locked);
    }

    #[test]
    fn throttles_after_repeated_failures() {
        let tmp = tempfile::tempdir().unwrap();
        let v = vault(tmp.path());
        v.setup("correct horse battery", VaultMode::Separate)
            .unwrap();
        v.lock();
        for _ in 0..MAX_FAILURES {
            assert!(matches!(
                v.unlock("nope nope nope"),
                Err(UnlockError::WrongPassphrase)
            ));
        }
        assert!(matches!(
            v.unlock("correct horse battery"),
            Err(UnlockError::Throttled(_))
        ));
    }

    #[test]
    fn recovery_key_sets_a_new_passphrase() {
        let tmp = tempfile::tempdir().unwrap();
        let v = vault(tmp.path());
        let rk = v
            .setup("correct horse battery", VaultMode::Account)
            .unwrap();
        assert_eq!(rk.len(), 39, "{rk}");
        assert_eq!(rk.matches('-').count(), 7, "{rk}");
        assert_eq!(
            v.info(),
            Some(VaultInfo {
                mode: VaultMode::Account,
                has_recovery_key: true
            })
        );
        v.write("notes", "a", b"kept").unwrap();
        v.lock();

        assert!(matches!(
            v.recover(
                "AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA",
                "new password here"
            ),
            Err(UnlockError::WrongRecoveryKey)
        ));
        assert!(matches!(
            v.recover("not a key", "new password here"),
            Err(UnlockError::WrongRecoveryKey)
        ));
        assert!(matches!(
            v.recover(&rk, "short"),
            Err(UnlockError::Invalid(_))
        ));
        // Typed back in lowercase without dashes still works.
        let typed = rk.to_lowercase().replace('-', " ");
        v.recover(&typed, "new password here").unwrap();
        assert_eq!(&v.read("notes", "a").unwrap().unwrap()[..], b"kept");

        let v = vault(tmp.path());
        assert!(matches!(
            v.unlock("correct horse battery"),
            Err(UnlockError::WrongPassphrase)
        ));
        v.unlock("new password here").unwrap();

        // A new recovery key replaces the old one.
        let rk2 = v.new_recovery_key().unwrap();
        assert_ne!(rk, rk2);
        v.lock();
        assert!(matches!(
            v.recover(&rk, "another password"),
            Err(UnlockError::WrongRecoveryKey)
        ));
        v.recover(&rk2, "another password").unwrap();
    }

    #[test]
    fn opens_version_1_vaults() {
        let tmp = tempfile::tempdir().unwrap();
        let params = fast();
        let mut data_key = Zeroizing::new([0u8; KEY_LEN]);
        random(&mut data_key[..]).unwrap();
        let slot = make_slot("correct horse battery", &data_key, WRAP_AAD, params).unwrap();
        let v1 = serde_json::json!({
            "version": 1, "kdf": "argon2id", "params": params,
            "salt": slot.salt, "wrapped_key": slot.wrapped_key,
        });
        std::fs::write(tmp.path().join("vault.json"), v1.to_string()).unwrap();

        let v = vault(tmp.path());
        assert_eq!(
            v.info(),
            Some(VaultInfo {
                mode: VaultMode::Separate,
                has_recovery_key: false
            })
        );
        assert!(matches!(
            v.recover(
                "AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA",
                "new password here"
            ),
            Err(UnlockError::NoRecoveryKey)
        ));
        v.unlock("correct horse battery").unwrap();
        // Adding a recovery key upgrades the file to version 2.
        let rk = v.new_recovery_key().unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(tmp.path().join("vault.json")).unwrap()).unwrap();
        assert_eq!(raw["version"], 2);
        v.lock();
        v.unlock("correct horse battery").unwrap();
        v.lock();
        v.recover(&rk, "new password here").unwrap();
    }

    #[test]
    fn recovery_key_normalization() {
        let k = new_recovery_key().unwrap();
        let n = normalize_recovery_key(&k).unwrap();
        assert_eq!(n.len(), 32);
        assert_eq!(normalize_recovery_key(&k.to_lowercase()), Some(n.clone()));
        assert_eq!(
            normalize_recovery_key("0018 AAAA AAAA AAAA AAAA AAAA AAAA AAAA"),
            Some("OOIBAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into())
        );
        assert_eq!(normalize_recovery_key("AAAA"), None);
        assert_eq!(normalize_recovery_key(&format!("{k}9")), None);
    }
}
