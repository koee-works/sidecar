//! The vault: Sidecar's encrypted storage for its own apps' data.
//!
//! - A random 256-bit data key encrypts every file (XChaCha20-Poly1305, random 192-bit nonce).
//! - The data key is stored wrapped by a key derived from the user's vault passphrase with
//!   Argon2id. Changing the passphrase later only re-wraps the data key.
//! - Each file's relative path is authenticated as associated data, so files can't be swapped
//!   or renamed without detection.
//! - The data key lives only in memory while the vault is unlocked. Locking (by hand, after
//!   idle time, or on restart) drops and zeroes it.
//!
//! On-disk layout under the data directory:
//!   vault.json          KDF parameters, salt, wrapped data key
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

#[derive(Serialize, Deserialize)]
struct VaultFile {
    version: u32,
    kdf: String,
    params: KdfParams,
    salt: String,
    /// nonce || wrapped data key, base64.
    wrapped_key: String,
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

    /// Creates the vault with a new random data key and leaves it unlocked.
    pub fn setup(&self, passphrase: &str) -> Result<()> {
        check_passphrase(passphrase)?;
        if self.vault_file().exists() {
            bail!("the vault already exists");
        }
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;

        let mut data_key = Zeroizing::new([0u8; KEY_LEN]);
        random(&mut data_key[..])?;
        let mut salt = [0u8; 16];
        random(&mut salt)?;
        let kek = derive_key(passphrase, &salt, self.params)?;
        let wrapped = seal(&kek, &data_key[..], WRAP_AAD)?;

        let file = VaultFile {
            version: 1,
            kdf: "argon2id".into(),
            params: self.params,
            salt: B64.encode(salt),
            wrapped_key: B64.encode(wrapped),
        };
        write_atomic(&self.vault_file(), &serde_json::to_vec_pretty(&file)?)?;

        let mut inner = self.inner.lock().unwrap();
        inner.key = Some(data_key);
        inner.last_used = Instant::now();
        Ok(())
    }

    pub fn unlock(&self, passphrase: &str) -> std::result::Result<(), UnlockError> {
        {
            let inner = self.inner.lock().unwrap();
            if let Some(until) = inner.locked_out_until {
                let now = Instant::now();
                if now < until {
                    return Err(UnlockError::Throttled(until - now));
                }
            }
        }
        let raw = std::fs::read(self.vault_file())
            .map_err(|e| UnlockError::Other(anyhow!("reading the vault file: {e}")))?;
        let file: VaultFile = serde_json::from_slice(&raw)
            .map_err(|e| UnlockError::Other(anyhow!("vault file is damaged: {e}")))?;
        if file.version != 1 || file.kdf != "argon2id" {
            return Err(UnlockError::Other(anyhow!("unsupported vault format")));
        }
        let salt = B64
            .decode(&file.salt)
            .map_err(|e| UnlockError::Other(e.into()))?;
        let wrapped = B64
            .decode(&file.wrapped_key)
            .map_err(|e| UnlockError::Other(e.into()))?;
        let kek = derive_key(passphrase, &salt, file.params).map_err(UnlockError::Other)?;

        let mut inner = self.inner.lock().unwrap();
        match open(&kek, &wrapped, WRAP_AAD) {
            Ok(plain) if plain.len() == KEY_LEN => {
                let mut key = Zeroizing::new([0u8; KEY_LEN]);
                key.copy_from_slice(&plain);
                inner.key = Some(key);
                inner.last_used = Instant::now();
                inner.failures = 0;
                inner.locked_out_until = None;
                Ok(())
            }
            _ => {
                inner.failures += 1;
                if inner.failures >= MAX_FAILURES {
                    inner.failures = 0;
                    inner.locked_out_until = Some(Instant::now() + LOCKOUT);
                }
                Err(UnlockError::WrongPassphrase)
            }
        }
    }

    pub fn lock(&self) {
        self.inner.lock().unwrap().key = None;
    }

    /// Locks the vault if it has been idle longer than the timeout. Called on every access
    /// and from a background timer.
    pub fn expire_if_idle(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.key.is_some() && inner.last_used.elapsed() > self.idle_timeout {
            inner.key = None;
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

    #[test]
    fn setup_unlock_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let v = vault(tmp.path());
        assert_eq!(v.state(), VaultState::Uninitialized);
        assert!(v.setup("short").is_err());
        v.setup("correct horse battery").unwrap();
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
        v.setup("correct horse battery").unwrap();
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
        v.setup("correct horse battery").unwrap();
        for bad in ["../x", "a/b", "", "A", "x.enc", &"a".repeat(65)] {
            assert!(v.write("notes", bad, b"x").is_err(), "{bad:?}");
        }
        assert!(v.write("..", "x", b"x").is_err());
    }

    #[test]
    fn locks_after_idle() {
        let tmp = tempfile::tempdir().unwrap();
        let v = Vault::new(tmp.path(), fast(), Duration::from_millis(50));
        v.setup("correct horse battery").unwrap();
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(v.state(), VaultState::Locked);
    }

    #[test]
    fn throttles_after_repeated_failures() {
        let tmp = tempfile::tempdir().unwrap();
        let v = vault(tmp.path());
        v.setup("correct horse battery").unwrap();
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
}
