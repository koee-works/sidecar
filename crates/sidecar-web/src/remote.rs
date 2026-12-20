//! Remote: saved SSH, RDP and VNC connections, SSH keys and trusted host keys, all kept
//! encrypted in the vault (app `remote`), plus short-lived tickets that hand a connection
//! from a normal request to the WebSocket that runs it.
//!
//! The browser never receives a saved password or a private key. It asks for a ticket
//! (`POST /api/remote/sessions`), which the Sidecar fills from the vault, then opens the
//! WebSocket with the ticket's id. The SSH bridge is [`crate::ssh`], the desktop bridge for
//! RDP and VNC is [`crate::guac`].

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use russh::keys::ssh_key::{private::Ed25519Keypair, HashAlg, LineEnding, PrivateKey};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::vault::{new_id, Vault, VaultError};

const APP: &str = "remote";
const CONNECTIONS: &str = "connections";
const KEYS: &str = "keys";
const KNOWN_HOSTS: &str = "known-hosts";

pub const MAX_CONNECTIONS: usize = 500;
pub const MAX_KEYS: usize = 50;
/// Sessions open at once. Each RDP session costs guacd tens of MB; a Pi 4 copes with a few.
pub const MAX_SESSIONS: usize = 4;
/// How long a ticket waits for its WebSocket.
const TICKET_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Ssh,
    Rdp,
    Vnc,
}

impl Kind {
    pub fn default_port(self) -> u16 {
        match self {
            Kind::Ssh => 22,
            Kind::Rdp => 3389,
            Kind::Vnc => 5900,
        }
    }
}

/// How the Sidecar signs in to the remote computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    /// One of the Sidecar's SSH keys (SSH only).
    Key,
    /// A password saved in the vault.
    Password,
    /// Ask for the password each time; nothing saved.
    Ask,
    /// No sign-in at the protocol level (VNC servers without a password, RDP that asks on
    /// its own login screen).
    None,
}

/// RDP security negotiation, as guacd names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RdpSecurity {
    #[default]
    Any,
    Nla,
    Tls,
    Rdp,
}

impl RdpSecurity {
    pub fn as_str(self) -> &'static str {
        match self {
            RdpSecurity::Any => "any",
            RdpSecurity::Nla => "nla",
            RdpSecurity::Tls => "tls",
            RdpSecurity::Rdp => "rdp",
        }
    }
}

fn yes() -> bool {
    true
}

/// A saved connection as stored in the vault.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: String,
    pub auth: Auth,
    #[serde(default)]
    pub key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// RDP only: Windows domain.
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub security: RdpSecurity,
    /// RDP only: accept the computer's own (self-signed) certificate. Windows uses one
    /// unless someone set up a real one, so this defaults to on.
    #[serde(default = "yes")]
    pub ignore_cert: bool,
    pub created: u64,
    #[serde(default)]
    pub last_used: Option<u64>,
}

/// What the browser sees: no password, only whether one is saved.
#[derive(Debug, Serialize)]
pub struct ConnectionView {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: Auth,
    pub key_id: Option<String>,
    pub has_password: bool,
    pub domain: String,
    pub security: RdpSecurity,
    pub ignore_cert: bool,
    pub created: u64,
    pub last_used: Option<u64>,
}

impl From<&Connection> for ConnectionView {
    fn from(c: &Connection) -> Self {
        ConnectionView {
            id: c.id.clone(),
            name: c.name.clone(),
            kind: c.kind,
            host: c.host.clone(),
            port: c.port,
            username: c.username.clone(),
            auth: c.auth,
            key_id: c.key_id.clone(),
            has_password: c.password.as_deref().is_some_and(|p| !p.is_empty()),
            domain: c.domain.clone(),
            security: c.security,
            ignore_cert: c.ignore_cert,
            created: c.created,
            last_used: c.last_used,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConnectionInput {
    #[serde(default)]
    pub name: String,
    pub kind: Kind,
    pub host: String,
    pub port: Option<u16>,
    #[serde(default)]
    pub username: String,
    pub auth: Auth,
    #[serde(default)]
    pub key_id: Option<String>,
    /// A new password to save. Left out (or null) keeps the saved one.
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub security: RdpSecurity,
    #[serde(default = "yes")]
    pub ignore_cert: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshKey {
    pub id: String,
    pub name: String,
    pub algorithm: String,
    /// One `authorized_keys` line.
    pub public: String,
    pub fingerprint: String,
    /// OpenSSH private key, unencrypted (the vault encrypts it).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub private: String,
    pub created: u64,
}

#[derive(Debug, Serialize)]
pub struct SshKeyView {
    pub id: String,
    pub name: String,
    pub algorithm: String,
    pub public: String,
    pub fingerprint: String,
    pub created: u64,
}

impl From<&SshKey> for SshKeyView {
    fn from(k: &SshKey) -> Self {
        SshKeyView {
            id: k.id.clone(),
            name: k.name.clone(),
            algorithm: k.algorithm.clone(),
            public: k.public.clone(),
            fingerprint: k.fingerprint.clone(),
            created: k.created,
        }
    }
}

/// A server's SSH host key the owner chose to trust.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownHost {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    /// `SHA256:...`, as `ssh-keygen -lf` prints it.
    pub fingerprint: String,
    pub added: u64,
}

#[derive(Debug)]
pub enum RemoteError {
    Vault(VaultError),
    NotFound,
    Invalid(String),
}

impl From<VaultError> for RemoteError {
    fn from(e: VaultError) -> Self {
        RemoteError::Vault(e)
    }
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteError::Vault(VaultError::Locked) => write!(f, "The vault is locked."),
            RemoteError::Vault(VaultError::Other(e)) => write!(f, "{e:#}"),
            RemoteError::NotFound => write!(f, "That connection or key doesn't exist."),
            RemoteError::Invalid(m) => write!(f, "{m}"),
        }
    }
}

pub type Result<T> = std::result::Result<T, RemoteError>;

fn invalid<T>(msg: impl Into<String>) -> Result<T> {
    Err(RemoteError::Invalid(msg.into()))
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ------------------------------------------------------------------------ validation

/// A host name, IPv4 address or IPv6 address (with or without brackets). Strict on
/// purpose: the value ends up in guacd's arguments and in error messages.
pub fn check_host(host: &str) -> Result<String> {
    let h = host.trim();
    let h = h
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(h);
    if h.is_empty() {
        return invalid("Enter the computer's name or address.");
    }
    if h.len() > 253 || h.starts_with('-') || h.starts_with('.') {
        return invalid("That isn't a valid computer name or address.");
    }
    if h.parse::<std::net::IpAddr>().is_ok() {
        return Ok(h.to_string());
    }
    let ok = h
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_');
    if !ok {
        return invalid("That isn't a valid computer name or address.");
    }
    Ok(h.to_ascii_lowercase())
}

fn check_text(label: &str, s: &str, max: usize) -> Result<String> {
    let s = s.trim();
    if s.chars().count() > max {
        return invalid(format!("{label} can be up to {max} characters."));
    }
    if s.chars().any(|c| c.is_control()) {
        return invalid(format!("{label} can't contain control characters."));
    }
    Ok(s.to_string())
}

pub fn check_password(p: &str) -> Result<()> {
    if p.len() > 1024 {
        return invalid("That password is too long.");
    }
    if p.contains('\0') {
        return invalid("Passwords can't contain a null character.");
    }
    Ok(())
}

/// Checks a connection the person typed (saved or quick) and fills defaults.
pub fn normalize(input: &ConnectionInput, keys: &[SshKey]) -> Result<ConnectionInput> {
    let mut c = input.clone();
    c.host = check_host(&input.host)?;
    c.username = check_text("The user name", &input.username, 128)?;
    c.domain = check_text("The domain", &input.domain, 128)?;
    let fallback = if c.username.is_empty() {
        c.host.clone()
    } else {
        format!("{}@{}", c.username, c.host)
    };
    c.name = check_text("The name", &input.name, 80)?;
    if c.name.is_empty() {
        c.name = fallback;
    }
    let port = input.port.unwrap_or(0);
    c.port = Some(if port == 0 {
        c.kind.default_port()
    } else {
        port
    });
    if let Some(p) = &c.password {
        check_password(p)?;
    }
    match (c.kind, c.auth) {
        (Kind::Ssh, Auth::None) => return invalid("SSH needs a key or a password."),
        (Kind::Rdp | Kind::Vnc, Auth::Key) => {
            return invalid("SSH keys only work for SSH connections.")
        }
        _ => {}
    }
    if c.kind == Kind::Ssh && c.username.is_empty() {
        return invalid("SSH needs a user name.");
    }
    if c.auth == Auth::Key {
        match &c.key_id {
            Some(id) if keys.iter().any(|k| &k.id == id) => {}
            Some(_) => return invalid("That SSH key doesn't exist any more."),
            None => return invalid("Choose which SSH key to use."),
        }
    } else {
        c.key_id = None;
    }
    if c.kind != Kind::Rdp {
        c.domain.clear();
        c.security = RdpSecurity::Any;
    }
    Ok(c)
}

// ------------------------------------------------------------------------ storage

fn load<T: for<'de> Deserialize<'de>>(vault: &Vault, name: &str) -> Result<Vec<T>> {
    match vault.read(APP, name)? {
        Some(raw) => serde_json::from_slice(&raw)
            .map_err(|e| RemoteError::Vault(VaultError::Other(anyhow::anyhow!("{name}: {e}")))),
        None => Ok(Vec::new()),
    }
}

fn save<T: Serialize>(vault: &Vault, name: &str, items: &[T]) -> Result<()> {
    let raw = Zeroizing::new(
        serde_json::to_vec(items).map_err(|e| RemoteError::Vault(VaultError::Other(e.into())))?,
    );
    vault.write(APP, name, &raw)?;
    Ok(())
}

pub fn connections(vault: &Vault) -> Result<Vec<Connection>> {
    load(vault, CONNECTIONS)
}

pub fn keys(vault: &Vault) -> Result<Vec<SshKey>> {
    load(vault, KEYS)
}

pub fn known_hosts(vault: &Vault) -> Result<Vec<KnownHost>> {
    load(vault, KNOWN_HOSTS)
}

pub fn get_connection(vault: &Vault, id: &str) -> Result<Connection> {
    connections(vault)?
        .into_iter()
        .find(|c| c.id == id)
        .ok_or(RemoteError::NotFound)
}

pub fn create_connection(vault: &Vault, input: &ConnectionInput) -> Result<Connection> {
    let keys = keys(vault)?;
    let c = normalize(input, &keys)?;
    let mut all = connections(vault)?;
    if all.len() >= MAX_CONNECTIONS {
        return invalid(format!("You can save up to {MAX_CONNECTIONS} connections."));
    }
    let password = match c.auth {
        Auth::Password => c.password.clone().filter(|p| !p.is_empty()),
        _ => None,
    };
    if c.auth == Auth::Password && password.is_none() {
        return invalid("Enter the password to save, or choose \u{201c}Ask each time\u{201d}.");
    }
    let conn = Connection {
        id: new_id().map_err(|e| RemoteError::Vault(VaultError::Other(e)))?,
        name: c.name,
        kind: c.kind,
        host: c.host,
        port: c.port.unwrap_or(0),
        username: c.username,
        auth: c.auth,
        key_id: c.key_id,
        password,
        domain: c.domain,
        security: c.security,
        ignore_cert: c.ignore_cert,
        created: now_ms(),
        last_used: None,
    };
    all.push(conn.clone());
    save(vault, CONNECTIONS, &all)?;
    Ok(conn)
}

pub fn update_connection(vault: &Vault, id: &str, input: &ConnectionInput) -> Result<Connection> {
    let keys = keys(vault)?;
    let c = normalize(input, &keys)?;
    let mut all = connections(vault)?;
    let existing = all
        .iter_mut()
        .find(|x| x.id == id)
        .ok_or(RemoteError::NotFound)?;
    let password = match c.auth {
        Auth::Password => match c.password.clone() {
            Some(p) if !p.is_empty() => Some(p),
            _ => existing.password.clone().filter(|p| !p.is_empty()),
        },
        _ => None,
    };
    if c.auth == Auth::Password && password.is_none() {
        return invalid("Enter the password to save, or choose \u{201c}Ask each time\u{201d}.");
    }
    existing.name = c.name;
    existing.kind = c.kind;
    existing.host = c.host;
    existing.port = c.port.unwrap_or(0);
    existing.username = c.username;
    existing.auth = c.auth;
    existing.key_id = c.key_id;
    existing.password = password;
    existing.domain = c.domain;
    existing.security = c.security;
    existing.ignore_cert = c.ignore_cert;
    let out = existing.clone();
    save(vault, CONNECTIONS, &all)?;
    Ok(out)
}

pub fn delete_connection(vault: &Vault, id: &str) -> Result<()> {
    let mut all = connections(vault)?;
    let before = all.len();
    all.retain(|c| c.id != id);
    if all.len() == before {
        return Err(RemoteError::NotFound);
    }
    save(vault, CONNECTIONS, &all)
}

pub fn mark_used(vault: &Vault, id: &str) -> Result<()> {
    let mut all = connections(vault)?;
    if let Some(c) = all.iter_mut().find(|c| c.id == id) {
        c.last_used = Some(now_ms());
        save(vault, CONNECTIONS, &all)?;
    }
    Ok(())
}

fn key_record(name: &str, key: &PrivateKey) -> Result<SshKey> {
    let other = |e: &dyn std::fmt::Display| {
        RemoteError::Vault(VaultError::Other(anyhow::anyhow!("ssh key: {e}")))
    };
    // The comment names the key as the Sidecar knows it, replacing any it came with.
    let mut public = key.public_key().clone();
    public.set_comment(format!(
        "{}@sidecar",
        name.replace(char::is_whitespace, "-")
    ));
    let line = public.to_openssh().map_err(|e| other(&e))?;
    let private = key.to_openssh(LineEnding::LF).map_err(|e| other(&e))?;
    Ok(SshKey {
        id: new_id().map_err(|e| RemoteError::Vault(VaultError::Other(e)))?,
        name: name.to_string(),
        algorithm: public.algorithm().as_str().to_string(),
        public: line,
        fingerprint: public.fingerprint(HashAlg::Sha256).to_string(),
        private: private.to_string(),
        created: now_ms(),
    })
}

fn add_key(vault: &Vault, record: SshKey) -> Result<SshKey> {
    let mut all = keys(vault)?;
    if all.len() >= MAX_KEYS {
        return invalid(format!("You can keep up to {MAX_KEYS} SSH keys."));
    }
    if let Some(dup) = all.iter().find(|k| k.fingerprint == record.fingerprint) {
        return invalid(format!(
            "That key is already here as \u{201c}{}\u{201d}.",
            dup.name
        ));
    }
    all.push(record.clone());
    save(vault, KEYS, &all)?;
    Ok(record)
}

fn key_name(name: &str) -> Result<String> {
    let n = check_text("The key name", name, 60)?;
    Ok(if n.is_empty() {
        "Sidecar key".into()
    } else {
        n
    })
}

/// Makes a new Ed25519 key on the Sidecar. The private half never leaves the vault.
pub fn generate_key(vault: &Vault, name: &str) -> Result<SshKey> {
    let name = key_name(name)?;
    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(seed.as_mut())
        .map_err(|e| RemoteError::Vault(VaultError::Other(anyhow::anyhow!("{e}"))))?;
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
    let record = key_record(&name, &key)?;
    add_key(vault, record)
}

/// Imports an existing private key (OpenSSH or PEM). A passphrase-protected key is
/// decrypted once here; the vault keeps it encrypted from then on.
pub fn import_key(vault: &Vault, name: &str, private: &str, passphrase: &str) -> Result<SshKey> {
    let name = key_name(name)?;
    if private.len() > 32 * 1024 {
        return invalid("That doesn't look like a private key (it's too large).");
    }
    let pass = (!passphrase.is_empty()).then_some(passphrase);
    let key = match russh::keys::decode_secret_key(private.trim(), pass) {
        Ok(k) => k,
        Err(e) => {
            let msg = e.to_string().to_ascii_lowercase();
            return if pass.is_none() && msg.contains("encrypt") {
                invalid("This key is protected with a passphrase. Enter it too.")
            } else if msg.contains("decrypt")
                || msg.contains("passphrase")
                || msg.contains("crypto")
            {
                invalid("The passphrase didn't open this key.")
            } else {
                invalid("That isn't a private key Sidecar can read. Paste the whole file, including the BEGIN and END lines.")
            };
        }
    };
    let record = key_record(&name, &key)?;
    add_key(vault, record)
}

pub fn delete_key(vault: &Vault, id: &str) -> Result<()> {
    let in_use: Vec<String> = connections(vault)?
        .into_iter()
        .filter(|c| c.key_id.as_deref() == Some(id))
        .map(|c| c.name)
        .collect();
    if !in_use.is_empty() {
        return invalid(format!(
            "Still used by {}. Change those connections first.",
            in_use.join(", ")
        ));
    }
    let mut all = keys(vault)?;
    let before = all.len();
    all.retain(|k| k.id != id);
    if all.len() == before {
        return Err(RemoteError::NotFound);
    }
    save(vault, KEYS, &all)
}

pub fn private_key(vault: &Vault, id: &str) -> Result<PrivateKey> {
    let k = keys(vault)?
        .into_iter()
        .find(|k| k.id == id)
        .ok_or(RemoteError::NotFound)?;
    russh::keys::decode_secret_key(&k.private, None)
        .map_err(|e| RemoteError::Vault(VaultError::Other(anyhow::anyhow!("stored key: {e}"))))
}

/// What the vault knows about a server's host key.
#[derive(Debug, PartialEq, Eq)]
pub enum HostKeyCheck {
    Trusted,
    /// Never seen this server (host and port).
    Unknown,
    /// Seen it before with a different key: possibly someone in the middle.
    Changed {
        previous: String,
    },
}

pub fn check_host_key(
    vault: &Vault,
    host: &str,
    port: u16,
    algorithm: &str,
    fingerprint: &str,
) -> Result<HostKeyCheck> {
    let all = known_hosts(vault)?;
    let same_server: Vec<&KnownHost> = all
        .iter()
        .filter(|k| k.host == host && k.port == port)
        .collect();
    if same_server.iter().any(|k| k.fingerprint == fingerprint) {
        return Ok(HostKeyCheck::Trusted);
    }
    // Servers offer several key types; only a different key of the same type is a change.
    match same_server.iter().find(|k| k.algorithm == algorithm) {
        Some(k) => Ok(HostKeyCheck::Changed {
            previous: k.fingerprint.clone(),
        }),
        None if same_server.is_empty() => Ok(HostKeyCheck::Unknown),
        None => Ok(HostKeyCheck::Unknown),
    }
}

pub fn trust_host_key(
    vault: &Vault,
    host: &str,
    port: u16,
    algorithm: &str,
    fingerprint: &str,
) -> Result<()> {
    let mut all = known_hosts(vault)?;
    all.retain(|k| !(k.host == host && k.port == port && k.algorithm == algorithm));
    all.push(KnownHost {
        id: new_id().map_err(|e| RemoteError::Vault(VaultError::Other(e)))?,
        host: host.to_string(),
        port,
        algorithm: algorithm.to_string(),
        fingerprint: fingerprint.to_string(),
        added: now_ms(),
    });
    save(vault, KNOWN_HOSTS, &all)
}

pub fn forget_host(vault: &Vault, id: &str) -> Result<()> {
    let mut all = known_hosts(vault)?;
    let before = all.len();
    all.retain(|k| k.id != id);
    if all.len() == before {
        return Err(RemoteError::NotFound);
    }
    save(vault, KNOWN_HOSTS, &all)
}

// ------------------------------------------------------------------------ tickets

/// Everything a session needs, read from the vault when the ticket was made.
pub struct Ticket {
    /// Saved connection, if any (for "last used").
    pub connection_id: Option<String>,
    pub name: String,
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub domain: String,
    pub security: RdpSecurity,
    pub ignore_cert: bool,
    pub password: Option<Zeroizing<String>>,
    pub key: Option<PrivateKey>,
    pub cols: u32,
    pub rows: u32,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub timezone: String,
    created: Instant,
}

impl Ticket {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        connection_id: Option<String>,
        c: &ConnectionInput,
        password: Option<Zeroizing<String>>,
        key: Option<PrivateKey>,
        view: &ViewSize,
    ) -> Ticket {
        Ticket {
            connection_id,
            name: c.name.clone(),
            kind: c.kind,
            host: c.host.clone(),
            port: c.port.unwrap_or_else(|| c.kind.default_port()),
            username: c.username.clone(),
            domain: c.domain.clone(),
            security: c.security,
            ignore_cert: c.ignore_cert,
            password,
            key,
            cols: view.cols.clamp(10, 500),
            rows: view.rows.clamp(4, 300),
            width: view.width.clamp(320, 7680),
            height: view.height.clamp(200, 4320),
            dpi: view.dpi.clamp(48, 384),
            timezone: view
                .timezone
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || "/_+-".contains(*c))
                .take(64)
                .collect(),
            created: Instant::now(),
        }
    }
}

/// The browser's view size, sent with the ticket request.
#[derive(Debug, Clone, Deserialize)]
pub struct ViewSize {
    #[serde(default = "default_cols")]
    pub cols: u32,
    #[serde(default = "default_rows")]
    pub rows: u32,
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_dpi")]
    pub dpi: u32,
    #[serde(default)]
    pub timezone: String,
}

fn default_cols() -> u32 {
    100
}
fn default_rows() -> u32 {
    30
}
fn default_width() -> u32 {
    1280
}
fn default_height() -> u32 {
    720
}
fn default_dpi() -> u32 {
    96
}

/// Tickets waiting for their WebSocket, and the count of open sessions.
#[derive(Default)]
pub struct Sessions {
    tickets: Mutex<HashMap<String, Ticket>>,
    open: Mutex<usize>,
}

/// Holds a session slot; frees it when dropped.
pub struct SessionSlot<'a>(&'a Sessions);

impl Drop for SessionSlot<'_> {
    fn drop(&mut self) {
        let mut n = self.0.open.lock().unwrap();
        *n = n.saturating_sub(1);
    }
}

impl Sessions {
    pub fn issue(&self, ticket: Ticket) -> anyhow::Result<String> {
        let id = format!("{}{}", new_id()?, new_id()?);
        let mut t = self.tickets.lock().unwrap();
        t.retain(|_, v| v.created.elapsed() < TICKET_TTL);
        if t.len() >= 16 {
            anyhow::bail!("too many connections are starting at once");
        }
        t.insert(id.clone(), ticket);
        Ok(id)
    }

    /// Takes a ticket (once) if it hasn't expired and is for `kind`.
    pub fn take(&self, id: &str, kinds: &[Kind]) -> Option<Ticket> {
        let mut t = self.tickets.lock().unwrap();
        t.retain(|_, v| v.created.elapsed() < TICKET_TTL);
        match t.get(id) {
            Some(ticket) if kinds.contains(&ticket.kind) => t.remove(id),
            _ => None,
        }
    }

    pub fn try_open(&self) -> Option<SessionSlot<'_>> {
        let mut n = self.open.lock().unwrap();
        if *n >= MAX_SESSIONS {
            return None;
        }
        *n += 1;
        Some(SessionSlot(self))
    }

    pub fn open_count(&self) -> usize {
        *self.open.lock().unwrap()
    }

    pub fn forget_tickets(&self) {
        self.tickets.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::{KdfParams, VaultMode};

    fn vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let v = Vault::new(
            dir.path(),
            KdfParams {
                memory_kib: 1024,
                iterations: 1,
                parallelism: 1,
            },
            Duration::from_secs(600),
        );
        v.setup("correct horse battery", VaultMode::Separate)
            .unwrap();
        (dir, v)
    }

    fn input(kind: Kind, auth: Auth) -> ConnectionInput {
        ConnectionInput {
            name: String::new(),
            kind,
            host: "NAS.local".into(),
            port: None,
            username: "karl".into(),
            auth,
            key_id: None,
            password: Some("hunter2".into()),
            domain: "WORK".into(),
            security: RdpSecurity::Nla,
            ignore_cert: true,
        }
    }

    #[test]
    fn hosts() {
        assert_eq!(check_host(" Server.Home ").unwrap(), "server.home");
        assert_eq!(check_host("[fd7a:115c::1]").unwrap(), "fd7a:115c::1");
        assert_eq!(check_host("100.64.0.5").unwrap(), "100.64.0.5");
        for bad in [
            "",
            "-oProxyCommand=x",
            "a b",
            "host;rm",
            "a,b",
            "x\ny",
            ".x",
        ] {
            assert!(check_host(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn connections_keep_passwords_private() {
        let (_d, v) = vault();
        let c = create_connection(&v, &input(Kind::Ssh, Auth::Password)).unwrap();
        assert_eq!(c.port, 22);
        assert_eq!(c.name, "karl@nas.local");
        let view = serde_json::to_string(&ConnectionView::from(&c)).unwrap();
        assert!(!view.contains("hunter2"));
        assert!(view.contains("\"has_password\":true"));
        // Editing without a password keeps the saved one.
        let mut edit = input(Kind::Ssh, Auth::Password);
        edit.password = None;
        edit.name = "NAS".into();
        let c2 = update_connection(&v, &c.id, &edit).unwrap();
        assert_eq!(c2.password.as_deref(), Some("hunter2"));
        assert_eq!(c2.name, "NAS");
        // Switching to "ask" forgets it.
        let c3 = update_connection(&v, &c.id, &input(Kind::Ssh, Auth::Ask)).unwrap();
        assert!(c3.password.is_none());
        // Domain and security only stick for RDP.
        assert!(c3.domain.is_empty());
        delete_connection(&v, &c.id).unwrap();
        assert!(connections(&v).unwrap().is_empty());
    }

    #[test]
    fn rules_per_kind() {
        let (_d, v) = vault();
        assert!(create_connection(&v, &input(Kind::Ssh, Auth::None)).is_err());
        assert!(create_connection(&v, &input(Kind::Vnc, Auth::Key)).is_err());
        assert!(create_connection(&v, &input(Kind::Ssh, Auth::Key)).is_err());
        let rdp = create_connection(&v, &input(Kind::Rdp, Auth::Ask)).unwrap();
        assert_eq!((rdp.port, rdp.domain.as_str()), (3389, "WORK"));
        let mut vnc = input(Kind::Vnc, Auth::None);
        vnc.username.clear();
        let vnc = create_connection(&v, &vnc).unwrap();
        assert_eq!((vnc.port, vnc.name.as_str()), (5900, "nas.local"));
    }

    #[test]
    fn keys_generate_import_and_guard() {
        let (_d, v) = vault();
        let k = generate_key(&v, "Laptop").unwrap();
        assert!(k.public.starts_with("ssh-ed25519 AAAA"));
        assert!(k.public.ends_with("Laptop@sidecar"));
        assert!(k.fingerprint.starts_with("SHA256:"));
        let view = serde_json::to_string(&SshKeyView::from(&k)).unwrap();
        assert!(!view.contains("PRIVATE"));
        let pk = private_key(&v, &k.id).unwrap();
        assert_eq!(
            pk.public_key().fingerprint(HashAlg::Sha256).to_string(),
            k.fingerprint
        );
        // The same key can't be imported twice.
        let stored = keys(&v).unwrap()[0].private.clone();
        assert!(import_key(&v, "again", &stored, "").is_err());
        assert!(import_key(&v, "junk", "not a key", "").is_err());
        // A key in use can't be deleted.
        let mut c = input(Kind::Ssh, Auth::Key);
        c.key_id = Some(k.id.clone());
        let conn = create_connection(&v, &c).unwrap();
        assert!(delete_key(&v, &k.id).is_err());
        delete_connection(&v, &conn.id).unwrap();
        delete_key(&v, &k.id).unwrap();
        // Now it can come back as an import.
        let again = import_key(&v, "back", &stored, "").unwrap();
        assert_eq!(again.fingerprint, k.fingerprint);
    }

    #[test]
    fn host_keys() {
        let (_d, v) = vault();
        let check = |fp: &str, alg: &str| check_host_key(&v, "nas", 22, alg, fp).unwrap();
        assert_eq!(check("SHA256:a", "ssh-ed25519"), HostKeyCheck::Unknown);
        trust_host_key(&v, "nas", 22, "ssh-ed25519", "SHA256:a").unwrap();
        assert_eq!(check("SHA256:a", "ssh-ed25519"), HostKeyCheck::Trusted);
        assert_eq!(
            check("SHA256:b", "ssh-ed25519"),
            HostKeyCheck::Changed {
                previous: "SHA256:a".into()
            }
        );
        // Another key type from the same server is just new.
        assert_eq!(check("SHA256:c", "rsa-sha2-512"), HostKeyCheck::Unknown);
        // Another port is another server.
        assert_eq!(
            check_host_key(&v, "nas", 2222, "ssh-ed25519", "SHA256:b").unwrap(),
            HostKeyCheck::Unknown
        );
        let id = known_hosts(&v).unwrap()[0].id.clone();
        forget_host(&v, &id).unwrap();
        assert_eq!(check("SHA256:b", "ssh-ed25519"), HostKeyCheck::Unknown);
    }

    #[test]
    fn tickets_are_single_use_and_typed() {
        let s = Sessions::default();
        let view: ViewSize = serde_json::from_str("{}").unwrap();
        let mut c = input(Kind::Ssh, Auth::Ask);
        c.port = Some(22);
        let id = s.issue(Ticket::new(None, &c, None, None, &view)).unwrap();
        assert!(s.take(&id, &[Kind::Rdp, Kind::Vnc]).is_none());
        assert!(s.take(&id, &[Kind::Ssh]).is_some());
        assert!(s.take(&id, &[Kind::Ssh]).is_none());
        let slots: Vec<_> = (0..MAX_SESSIONS).map(|_| s.try_open().unwrap()).collect();
        assert!(s.try_open().is_none());
        drop(slots);
        assert_eq!(s.open_count(), 0);
    }
}
