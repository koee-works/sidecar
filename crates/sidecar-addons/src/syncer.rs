//! Runs sync (docs/sync.md): the encrypted Synced folder, the engine's download, connections,
//! and the syncs themselves. Every program that touches the folder or the network runs in a
//! unit of its own, under the `sidecar-sync` account; this process only starts and stops them.
//!
//! Below `data/sync`, all encrypted with a key from the vault:
//! - `connections.json`: this manager's list. The engine's account can't change it.
//! - `folders/<name>`: one per connection, shared with the web app through the account's group.
//! - `private/`: the engine's: sign-ins, known servers, its SSH key and lists of files.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sidecar_addons::manifest::valid_folder_name;
use sidecar_addons::render;
use sidecar_addons::sync::{
    self, Checked, Connection, Digest, Engine, Kind, Mode, NewConnection, State, Status,
    SyncRequest, SyncResponse, USER,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use zeroize::Zeroizing;

use crate::{fscrypt, system};

const SPARE_BYTES: u64 = 500_000_000;
const RUN_LIMIT: Duration = Duration::from_secs(24 * 3600);
/// For one question to the other end. sidecar-web waits up to 90 seconds.
const ASK_LIMIT: Duration = Duration::from_secs(40);
/// How long the owner may take to sign in to a cloud.
const SIGN_IN_LIMIT: Duration = Duration::from_secs(900);
const MAX_CONNECTIONS: usize = 8;
const SHOWN_CONFLICTS: usize = 50;
const BUSY: &str = "a sync is running. Try again when it's done";
const LOCKED: &str = "unlock the vault first";
const RETRY_OFFLINE: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Saved {
    next: u32,
    every_minutes: u32,
    #[serde(default)]
    keep_running: bool,
    #[serde(default)]
    connections: BTreeMap<String, Known>,
}

impl Default for Saved {
    fn default() -> Self {
        Saved {
            next: 1,
            every_minutes: sync::DEFAULT_INTERVAL,
            keep_running: false,
            connections: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Known {
    name: String,
    kind: Kind,
    place: String,
    #[serde(default)]
    encryption_key: Option<String>,
    /// The first sync worked, so the engine knows what was on both sides.
    #[serde(default)]
    begun: bool,
    #[serde(default)]
    last_ok: Option<u64>,
}

/// What happened last. Not saved.
#[derive(Debug, Clone, Default)]
struct Live {
    trouble: Option<(State, String)>,
    running: bool,
    done_bytes: u64,
    total_bytes: u64,
    files: u64,
    conflicts: Vec<String>,
    conflict_count: u64,
    tried: Option<Instant>,
}

struct SignIn {
    id: String,
    checked: Checked,
    child: Child,
    log: BufReader<tokio::process::ChildStderr>,
    since: Instant,
}

#[derive(Default)]
struct Inner {
    open: bool,
    problem: Option<String>,
    saved: Saved,
    live: HashMap<String, Live>,
    engine: Engine,
    metered: bool,
    public_key: String,
    /// What an SSH server said about itself: (host, port) -> (known_hosts lines, fingerprint).
    servers: HashMap<(String, u16), (String, String)>,
}

pub struct Syncer {
    engines: PathBuf,
    /// `data/sync`.
    dir: PathBuf,
    inner: Mutex<Inner>,
    /// Whoever holds it may run the engine and open or close the folder.
    turn: tokio::sync::Mutex<()>,
    sign_in: tokio::sync::Mutex<Option<SignIn>>,
    wake: tokio::sync::Notify,
}

/// Units that are stopped when the vault locks.
const UNITS: &str = "sidecar-sync-*.service";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Runs a program in a locked-down unit as the engine's account. `what` names the unit.
fn sandboxed(what: &str, dir: &Path, program: &str, args: &[String]) -> Command {
    let mut c = Command::new("/usr/bin/systemd-run");
    c.args([
        "--quiet",
        "--wait",
        "--pipe",
        "--collect",
        "--expand-environment=no",
    ]);
    c.arg(format!("--unit=sidecar-sync-{what}"));
    for p in [
        format!("User={USER}"),
        format!("Group={USER}"),
        // Files are shared with the web app through the group.
        "UMask=0007".into(),
        // Dates of files the web app saved are set too. Nothing else is writable here.
        "AmbientCapabilities=CAP_FOWNER".into(),
        "CapabilityBoundingSet=CAP_FOWNER".into(),
        "NoNewPrivileges=yes".into(),
        "ProtectSystem=strict".into(),
        format!("ReadWritePaths=-{}", dir.display()),
        "InaccessiblePaths=-/var/lib/sidecar -/etc/sidecar -/etc/authelia -/run/sidecar -/run/sidecar-addons -/boot/firmware".into(),
        "ProtectHome=yes".into(),
        "PrivateTmp=yes".into(),
        "PrivateDevices=yes".into(),
        "ProtectProc=invisible".into(),
        "ProtectKernelModules=yes".into(),
        "ProtectKernelTunables=yes".into(),
        "ProtectControlGroups=yes".into(),
        "RestrictNamespaces=yes".into(),
        "RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK".into(),
        "LockPersonality=yes".into(),
        "SystemCallArchitectures=native".into(),
        "MemoryMax=1200M".into(),
        "TasksMax=256".into(),
        "CPUWeight=30".into(),
        "IOWeight=30".into(),
        "TimeoutStopSec=20".into(),
    ] {
        c.arg(format!("--property={p}"));
    }
    c.args([
        "--setenv=LC_ALL=C.UTF-8",
        "--setenv=HOME=/nonexistent",
        "--setenv=GOMEMLIMIT=400MiB",
        "--",
        program,
    ]);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

struct Output {
    ok: bool,
    stdout: Vec<u8>,
    stderr: String,
}

async fn finish(mut cmd: Command, stdin: Option<&[u8]>, limit: Duration) -> Result<Output> {
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn().context("starting a sync task")?;
    let work = async {
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            // It may stop reading early when it fails; its exit says so.
            pipe.write_all(data).await.ok();
        }
        child.wait_with_output().await
    };
    let out = tokio::time::timeout(limit, work)
        .await
        .context("it took too long")??;
    Ok(Output {
        ok: out.status.success(),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

impl Syncer {
    pub fn new(state_dir: &Path) -> Arc<Self> {
        let me = Syncer {
            engines: state_dir.join("sync-engine"),
            dir: render::data(state_dir, sync::ID),
            inner: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
            sign_in: tokio::sync::Mutex::default(),
            wake: tokio::sync::Notify::new(),
        };
        if me.engine_path().is_some() {
            me.inner.lock().unwrap().engine = Engine::Ready;
        }
        Arc::new(me)
    }

    fn private(&self) -> PathBuf {
        self.dir.join("private")
    }
    fn folder(&self, name: &str) -> PathBuf {
        self.dir.join("folders").join(name)
    }
    fn config(&self, id: &str) -> PathBuf {
        self.private().join(format!("{id}.conf"))
    }

    /// This version's engine, or an older one until the new one is downloaded.
    fn engine_path(&self) -> Option<PathBuf> {
        let current = self.engines.join(sync::VERSION).join("rclone");
        if current.is_file() {
            return Some(current);
        }
        std::fs::read_dir(&self.engines)
            .ok()?
            .flatten()
            .map(|e| e.path().join("rclone"))
            .find(|p| p.is_file())
    }

    fn is_open(&self) -> bool {
        self.inner.lock().unwrap().open
    }

    fn known(&self, id: &str) -> Result<Known> {
        let inner = self.inner.lock().unwrap();
        inner
            .saved
            .connections
            .get(id)
            .cloned()
            .context("that connection is gone")
    }

    fn live(&self, id: &str, change: impl FnOnce(&mut Live)) {
        change(
            self.inner
                .lock()
                .unwrap()
                .live
                .entry(id.into())
                .or_default(),
        );
    }

    fn save(&self, change: impl FnOnce(&mut Saved)) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        if !inner.open {
            bail!(LOCKED);
        }
        let mut next = inner.saved.clone();
        change(&mut next);
        let tmp = self.dir.join("connections.json.new");
        let f = std::fs::File::create(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer_pretty(&f, &next)?;
        f.sync_all()?;
        std::fs::rename(&tmp, self.dir.join("connections.json"))?;
        inner.saved = next;
        Ok(())
    }

    // ------------------------------------------------------------------- lock and unlock

    /// The vault opened. Nothing to do until sync is turned on.
    pub async fn unlock(self: &Arc<Self>, key: Zeroizing<[u8; fscrypt::KEY_LEN]>) {
        if self.engine_path().is_none() {
            return;
        }
        let result = {
            let _turn = self.turn.lock().await;
            self.open_folder(&key).await
        };
        if let Err(e) = result {
            tracing::error!("could not open the Synced folder: {e:#}");
            self.inner.lock().unwrap().problem = Some(format!("{e:#}"));
            return;
        }
        if !self.engines.join(sync::VERSION).exists() {
            // A Sidecar update brought a newer engine. Without internet the old one runs on.
            let me = self.clone();
            tokio::spawn(async move {
                if let Err(e) = me.download().await {
                    tracing::warn!("no newer sync engine for now: {e:#}");
                }
            });
        }
        self.wake.notify_one();
    }

    /// The caller holds the turn.
    async fn open_folder(&self, key: &Zeroizing<[u8; fscrypt::KEY_LEN]>) -> Result<()> {
        if self.is_open() {
            return Ok(());
        }
        if system::uid_of(USER).is_none() {
            bail!("the account {USER} is missing");
        }
        crate::manager::open_encrypted(&self.dir, key, "Synced").await?;
        // Readable through the group, but only root changes what's directly in here.
        for (path, mode, owner) in [
            (self.dir.clone(), 0o750, format!("root:{USER}")),
            (self.dir.join("folders"), 0o750, format!("root:{USER}")),
            (self.private(), 0o700, format!("{USER}:{USER}")),
        ] {
            if !path.exists() {
                std::fs::create_dir(&path)?;
            }
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
            system::chown(&path, &owner).await?;
        }
        let saved = match std::fs::read(self.dir.join("connections.json")) {
            Ok(raw) => {
                serde_json::from_slice(&raw).context("the list of connections is damaged")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(e.into()),
        };
        self.write_private("filters.txt", sync::FILTERS.as_bytes())
            .await?;
        let public_key = self.ssh_key().await?;
        let mut inner = self.inner.lock().unwrap();
        inner.saved = saved;
        inner.public_key = public_key;
        inner.live.clear();
        inner.problem = None;
        inner.open = true;
        Ok(())
    }

    pub async fn lock(&self) -> Result<()> {
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.open && inner.saved.keep_running {
                return Ok(());
            }
            // First, so nothing new starts.
            inner.open = false;
            inner.problem = None;
        }
        self.close().await
    }

    /// Stops the engine and closes the folder.
    async fn close(&self) -> Result<()> {
        if !self.dir.exists() {
            return Ok(());
        }
        system::run("/usr/bin/systemctl", &["stop", UNITS]).await?;
        self.sign_in.lock().await.take();
        let _turn = self.turn.lock().await;
        if self.is_open() {
            return Ok(()); // unlocked again meanwhile
        }
        // Whatever held the turn may have started one more.
        system::run("/usr/bin/systemctl", &["stop", UNITS]).await?;
        {
            // Sign-in secrets and names don't stay in memory either.
            let mut inner = self.inner.lock().unwrap();
            inner.saved = Saved::default();
            inner.live.clear();
            inner.servers.clear();
            inner.public_key.clear();
        }
        for _ in 0..20 {
            if fscrypt::close(&self.dir).context("closing the Synced folder")? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        bail!("some synced files are still in use, so they stay readable for now")
    }

    // --------------------------------------------------------------------------- programs

    async fn run(
        &self,
        what: &str,
        program: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        limit: Duration,
    ) -> Result<Output> {
        let args: Vec<_> = args.iter().map(ToString::to_string).collect();
        finish(sandboxed(what, &self.dir, program, &args), stdin, limit).await
    }

    /// Writes as the engine's account: it owns the folder, so a link planted there leads
    /// nowhere it couldn't go itself.
    async fn write_private(&self, name: &str, content: &[u8]) -> Result<()> {
        let to = format!("of={}", self.private().join(name).display());
        let out = self
            .run(
                "write",
                "/usr/bin/dd",
                &[&to, "status=none"],
                Some(content),
                ASK_LIMIT,
            )
            .await?;
        if !out.ok {
            bail!(
                "couldn't save to the encrypted folder: {}",
                out.stderr.trim()
            );
        }
        Ok(())
    }

    async fn remove_private(&self, id: &str) {
        let files = [format!("{id}.conf"), format!("{id}.hosts"), id.to_string()]
            .map(|f| self.private().join(f).display().to_string());
        let mut args = vec!["-rf", "--"];
        args.extend(files.iter().map(String::as_str));
        self.run("clean", "/usr/bin/rm", &args, None, ASK_LIMIT)
            .await
            .ok();
    }

    /// The Sidecar's own SSH key for servers, made once. Returns the public half.
    async fn ssh_key(&self) -> Result<String> {
        let path = self.private().join("id_ed25519").display().to_string();
        let args = ["-y", "-f", &path];
        let mut out = self
            .run("key", "/usr/bin/ssh-keygen", &args, None, ASK_LIMIT)
            .await?;
        if !out.ok {
            let make = [
                "-q", "-t", "ed25519", "-N", "", "-C", "sidecar", "-f", &path,
            ];
            self.run("key", "/usr/bin/ssh-keygen", &make, None, ASK_LIMIT)
                .await?;
            out = self
                .run("key", "/usr/bin/ssh-keygen", &args, None, ASK_LIMIT)
                .await?;
        }
        if !out.ok {
            // Only sign-in by key needs it.
            tracing::warn!("no SSH key for sync: {}", out.stderr.trim());
            return Ok(String::new());
        }
        let key = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(if key.contains("sidecar") {
            key
        } else {
            format!("{key} sidecar")
        })
    }

    fn engine_command(&self, what: &str, id: &str, args: &[String]) -> Result<Command> {
        let engine = self.engine_path().context("sync isn't turned on")?;
        let mut all = vec![
            format!("--config={}", self.config(id).display()),
            "--contimeout=15s".into(),
            "--timeout=60s".into(),
            "--ask-password=false".into(),
        ];
        all.extend_from_slice(args);
        Ok(sandboxed(
            what,
            &self.dir,
            engine.to_str().context("odd path")?,
            &all,
        ))
    }

    /// One short question to the other end.
    async fn ask(
        &self,
        id: &str,
        kind: Kind,
        args: &[&str],
        stdin: Option<&[u8]>,
    ) -> Result<Output> {
        let mut all: Vec<_> = args.iter().map(ToString::to_string).collect();
        all.extend(["--retries=1".into(), "--low-level-retries=2".into()]);
        let out = finish(self.engine_command("ask", id, &all)?, stdin, ASK_LIMIT)
            .await
            .map_err(|_| anyhow::anyhow!("the other end took too long to answer"))?;
        if !out.ok {
            bail!("{}", sync::explain(&out.stderr, kind).1);
        }
        Ok(out)
    }

    /// Scrambles a secret the way the engine's configuration wants it.
    async fn obscure(&self, secret: &str) -> Result<String> {
        if secret.is_empty() {
            return Ok(String::new());
        }
        let engine = self.engine_path().context("sync isn't turned on")?;
        let engine = engine.to_str().context("odd path")?;
        let out = self
            .run(
                "write",
                engine,
                &["obscure", "-"],
                Some(secret.as_bytes()),
                ASK_LIMIT,
            )
            .await?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.ok || text.is_empty() {
            bail!("couldn't store the password");
        }
        Ok(text)
    }

    // ----------------------------------------------------------------------- the engine

    async fn download(&self) -> Result<()> {
        let (url, sum) = sync::engine().context("sync doesn't work on this kind of processor")?;
        if system::free_bytes(&self.engines).is_some_and(|f| f < 2 * SPARE_BYTES) {
            bail!("there isn't enough room on the Sidecar's card");
        }
        let args = [
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--max-filesize",
            "100000000",
            "--connect-timeout",
            "20",
            &url,
        ];
        let out = self
            .run(
                "download",
                "/usr/bin/curl",
                &args,
                None,
                Duration::from_secs(1800),
            )
            .await?;
        if !out.ok {
            tracing::warn!("{}", out.stderr.trim());
            bail!("couldn't download the sync engine. Check the Sidecar's internet connection");
        }
        let got: String = Sha256::digest(&out.stdout)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if got != sum {
            bail!("the downloaded sync engine isn't the expected one, so it was thrown away");
        }
        let tmp = self.engines.join("new");
        std::fs::remove_dir_all(&tmp).ok();
        std::fs::create_dir(&tmp)?;
        let package = tmp.join("rclone.deb");
        std::fs::write(&package, &out.stdout)?;
        drop(out);
        let unpacked = tmp.join("x");
        let path = |p: &Path| p.to_str().map(str::to_owned).context("odd path");
        system::run(
            "/usr/bin/dpkg-deb",
            &["--extract", &path(&package)?, &path(&unpacked)?],
        )
        .await?;
        let _turn = self.turn.lock().await;
        let place = self.engines.join(sync::VERSION);
        std::fs::remove_dir_all(&place).ok();
        std::fs::create_dir(&place)?;
        std::fs::rename(unpacked.join("usr/bin/rclone"), place.join("rclone"))?;
        for old in std::fs::read_dir(&self.engines)?.flatten() {
            if old.path() != place {
                std::fs::remove_dir_all(old.path()).ok();
            }
        }
        Ok(())
    }

    async fn turn_on(
        self: &Arc<Self>,
        key: Option<Zeroizing<[u8; fscrypt::KEY_LEN]>>,
    ) -> Result<()> {
        let key = key.context(LOCKED)?;
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.engine == Engine::Downloading || (inner.engine == Engine::Ready && inner.open)
            {
                return Ok(());
            }
            inner.engine = Engine::Downloading;
        }
        let me = self.clone();
        tokio::spawn(async move {
            let result = async {
                std::fs::create_dir_all(&me.engines)?;
                if me.engine_path().is_none() {
                    me.download().await?;
                }
                let _turn = me.turn.lock().await;
                me.open_folder(&key).await
            }
            .await;
            me.inner.lock().unwrap().engine = match result {
                Ok(()) => Engine::Ready,
                Err(e) => {
                    tracing::error!("sync isn't on: {e:#}");
                    Engine::Failed(format!("{e:#}"))
                }
            };
        });
        Ok(())
    }

    async fn turn_off(&self) -> Result<()> {
        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.open {
                bail!(LOCKED);
            }
            if !inner.saved.connections.is_empty() || !self.leftovers(&inner.saved).is_empty() {
                bail!("remove the connections and their folders first");
            }
            inner.open = false;
            inner.engine = Engine::Off;
        }
        self.close().await?;
        let _turn = self.turn.lock().await;
        std::fs::remove_dir_all(&self.dir)?;
        std::fs::remove_dir_all(&self.engines)?;
        Ok(())
    }

    // ----------------------------------------------------------------------- connections

    fn leftovers(&self, saved: &Saved) -> Vec<String> {
        let mut all: Vec<_> = std::fs::read_dir(self.dir.join("folders"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| valid_folder_name(n) && saved.connections.values().all(|c| c.name != *n))
            .collect();
        all.sort();
        all
    }

    async fn check_server(&self, host: &str, port: Option<u16>) -> Result<String> {
        if !self.is_open() {
            bail!(LOCKED);
        }
        let host = sync::check_host(host).map_err(anyhow::Error::msg)?;
        let port = port.filter(|p| *p != 0).unwrap_or(22);
        let port_s = port.to_string();
        let args = ["-T", "10", "-p", &port_s, "--", &host];
        let scan = self
            .run("scan", "/usr/bin/ssh-keyscan", &args, None, ASK_LIMIT)
            .await?;
        let lines: String = String::from_utf8_lossy(&scan.stdout)
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| format!("{l}\n"))
            .collect();
        if lines.is_empty() {
            bail!("no SSH server answered at {host}, port {port}");
        }
        // The one most servers show first, and what `ssh` asks about.
        let best = ["ssh-ed25519", "ecdsa-", "ssh-rsa"]
            .iter()
            .find_map(|kind| {
                lines
                    .lines()
                    .find(|l| l.split(' ').nth(1).is_some_and(|k| k.starts_with(kind)))
            })
            .context("the server uses a kind of key that Sidecar doesn't know")?;
        let out = self
            .run(
                "scan",
                "/usr/bin/ssh-keygen",
                &["-l", "-f", "-"],
                Some(format!("{best}\n").as_bytes()),
                ASK_LIMIT,
            )
            .await?;
        let text = String::from_utf8_lossy(&out.stdout);
        let print = text
            .split_whitespace()
            .find(|w| w.starts_with("SHA256:"))
            .context("couldn't read the server's fingerprint")?
            .to_string();
        self.inner
            .lock()
            .unwrap()
            .servers
            .insert((host, port), (lines, print.clone()));
        Ok(print)
    }

    /// Checks the form and stores what the engine needs. The caller holds the turn.
    async fn prepare(&self, new: &NewConnection) -> Result<(String, Checked)> {
        let id = {
            let inner = self.inner.lock().unwrap();
            if !inner.open {
                bail!(LOCKED);
            }
            if inner.saved.connections.len() >= MAX_CONNECTIONS {
                bail!("that's the most connections a Sidecar can have");
            }
            let taken = |c: &Known| c.name.eq_ignore_ascii_case(new.name.trim());
            if inner.saved.connections.values().any(taken) {
                bail!("there's already a connection by that name");
            }
            format!("c{}", inner.saved.next)
        };
        let private = self.private().display().to_string();
        let checked = new
            .check(&private, &id, || {
                let mut random = [0u8; 20];
                getrandom(&mut random);
                sync::new_key(random)
            })
            .map_err(anyhow::Error::msg)?;
        if new.kind == Kind::Ssh {
            let host = sync::check_host(&new.host).map_err(anyhow::Error::msg)?;
            let at = (host, new.port.filter(|p| *p != 0).unwrap_or(22));
            let seen = self.inner.lock().unwrap().servers.get(&at).cloned();
            let lines = match seen {
                Some((lines, print)) if print == new.fingerprint => lines,
                _ => bail!("check the server's fingerprint first"),
            };
            self.write_private(&format!("{id}.hosts"), lines.as_bytes())
                .await?;
        }
        let password = self.obscure(&checked.password).await?;
        let key = self
            .obscure(checked.encryption_key.as_deref().unwrap_or(""))
            .await?;
        self.write_private(
            &format!("{id}.conf"),
            checked.config(&password, &key).as_bytes(),
        )
        .await?;
        Ok((id, checked))
    }

    /// Tries the other end, then adds the connection. The caller holds the turn.
    async fn add(&self, id: &str, c: Checked) -> Result<()> {
        self.ask(id, c.kind, &["mkdir", sync::REMOTE], None).await?;
        let marker = format!("{}{}", sync::REMOTE, sync::MARKER);
        // Shows that Sidecar may write there, too.
        self.ask(
            id,
            c.kind,
            &["rcat", &marker],
            Some(sync::MARKER_TEXT.as_bytes()),
        )
        .await?;
        let folder = self.folder(&c.name);
        if !folder.exists() {
            std::fs::create_dir(&folder)?;
            system::chown(&folder, &format!("{USER}:{USER}")).await?;
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o2770))?;
        }
        self.save(|s| {
            s.next += 1;
            s.connections.insert(
                id.into(),
                Known {
                    name: c.name,
                    kind: c.kind,
                    place: c.place,
                    encryption_key: c.encryption_key,
                    begun: false,
                    last_ok: None,
                },
            );
        })?;
        self.wake.notify_one();
        Ok(())
    }

    async fn connect(&self, new: &NewConnection) -> Result<()> {
        if new.kind.has_sign_in_page() {
            bail!("sign in to {} first", new.kind.label());
        }
        let _turn = self.turn.try_lock().map_err(|_| anyhow::anyhow!(BUSY))?;
        let (id, checked) = self.prepare(new).await?;
        let added = self.add(&id, checked).await;
        if added.is_err() {
            self.remove_private(&id).await;
        }
        added
    }

    /// Starts the engine's own sign-in. It listens on this Sidecar for the browser to come back,
    /// but the browser is on another computer: the owner brings the address over instead.
    async fn begin_sign_in(&self, new: &NewConnection) -> Result<String> {
        if !new.kind.has_sign_in_page() {
            bail!("only clouds have a sign-in page");
        }
        let mut slot = self.sign_in.lock().await;
        if let Some(old) = slot.take() {
            self.drop_sign_in(old).await;
        }
        let _turn = self.turn.try_lock().map_err(|_| anyhow::anyhow!(BUSY))?;
        let (id, checked) = self.prepare(new).await?;
        let args = [
            "config",
            "update",
            "base",
            "config_is_local=true",
            "config_refresh_token=true",
        ]
        .map(String::from);
        let mut child = self.engine_command("signin", &id, &args)?.spawn()?;
        let mut log = BufReader::new(child.stderr.take().context("no log")?);
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            let mut line = String::new();
            while log.read_line(&mut line).await? > 0 {
                if let Some(path) = sync::sign_in_start(&line) {
                    return Ok(path);
                }
                line.clear();
            }
            bail!("the sync engine didn't start the sign-in")
        })
        .await
        .context("the sync engine didn't start the sign-in")
        .and_then(|r| r);
        let mut url = None;
        if let Ok(path) = found {
            for _ in 0..10 {
                if let Ok(answer) = visit(&path).await {
                    url = answer.lines().find_map(|l| {
                        let (k, v) = l.split_once(": ")?;
                        k.eq_ignore_ascii_case("location")
                            .then(|| v.trim().to_string())
                    });
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        let started = SignIn {
            id,
            checked,
            child,
            log,
            since: Instant::now(),
        };
        match url.filter(|u| u.starts_with("https://")) {
            Some(url) => {
                *slot = Some(started);
                Ok(url)
            }
            None => {
                self.drop_sign_in(started).await;
                bail!("couldn't start the sign-in")
            }
        }
    }

    async fn drop_sign_in(&self, s: SignIn) {
        system::run(
            "/usr/bin/systemctl",
            &["stop", "sidecar-sync-signin.service"],
        )
        .await
        .ok();
        drop(s.child);
        self.remove_private(&s.id).await;
    }

    async fn finish_sign_in(&self, address: &str) -> Result<()> {
        // Checked before the sign-in is taken, so a slip can be corrected.
        let path = sync::sign_in_answer(address).map_err(anyhow::Error::msg)?;
        let mut slot = self.sign_in.lock().await;
        let Some(mut s) = slot.take().filter(|s| s.since.elapsed() < SIGN_IN_LIMIT) else {
            bail!("that sign-in is over. Start again");
        };
        let _turn = self.turn.lock().await;
        let result = async {
            visit(&path)
                .await
                .context("that sign-in is over. Start again")?;
            // It fetches its permission now, and for OneDrive looks up which drive to use.
            let mut text = String::new();
            let ended = tokio::time::timeout(ASK_LIMIT, async {
                // Without limits a confused engine could talk forever.
                (&mut s.log)
                    .take(200_000)
                    .read_to_string(&mut text)
                    .await
                    .ok();
                s.child.wait().await
            })
            .await;
            match ended {
                Ok(Ok(status)) if status.success() => {}
                _ => {
                    let (_, why) = sync::explain(&text, s.checked.kind);
                    bail!("{why}");
                }
            }
            self.add(&s.id, s.checked.clone()).await
        }
        .await;
        if result.is_err() {
            self.drop_sign_in(s).await;
        }
        result
    }

    async fn disconnect(&self, id: &str, delete_files: bool) -> Result<()> {
        let known = self.known(id)?;
        if !self.is_open() {
            bail!(LOCKED);
        }
        if self
            .inner
            .lock()
            .unwrap()
            .live
            .get(id)
            .is_some_and(|l| l.running)
        {
            system::run("/usr/bin/systemctl", &["stop", "sidecar-sync-run.service"])
                .await
                .ok();
        }
        let _turn = self.turn.lock().await;
        self.save(|s| {
            s.connections.remove(id);
        })?;
        self.inner.lock().unwrap().live.remove(id);
        self.remove_private(id).await;
        if delete_files {
            std::fs::remove_dir_all(self.folder(&known.name)).context("erasing its folder")?;
        }
        Ok(())
    }

    async fn delete_leftover(&self, name: &str) -> Result<()> {
        let _turn = self.turn.lock().await;
        let left = {
            let inner = self.inner.lock().unwrap();
            if !inner.open {
                bail!(LOCKED);
            }
            self.leftovers(&inner.saved)
        };
        if !left.iter().any(|l| l == name) {
            bail!("that folder is gone or in use");
        }
        std::fs::remove_dir_all(self.folder(name)).context("erasing the folder")
    }

    // --------------------------------------------------------------------------- syncing

    /// Runs for as long as the manager does: syncs whatever is due.
    pub async fn work(self: Arc<Self>) {
        loop {
            tokio::select! {
                () = self.wake.notified() => {}
                () = tokio::time::sleep(Duration::from_secs(20)) => {}
            }
            if !self.is_open() || self.inner.lock().unwrap().saved.connections.is_empty() {
                continue;
            }
            let metered = metered().await;
            self.inner.lock().unwrap().metered = metered;
            if metered {
                continue;
            }
            for id in self.due() {
                self.sync(&id, Mode::Normal).await;
            }
        }
    }

    fn due(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let every = Duration::from_secs(u64::from(inner.saved.every_minutes) * 60);
        inner
            .saved
            .connections
            .iter()
            .filter(|(id, k)| {
                let live = inner.live.get(*id);
                let trouble = live.and_then(|l| l.trouble.as_ref()).map(|t| t.0);
                let waited = live.and_then(|l| l.tried).map(|t| t.elapsed());
                match (trouble, waited) {
                    // The owner has to decide first.
                    (Some(State::Held | State::Unsure), _) => false,
                    // The first sync comes right after connecting, whatever the setting.
                    (_, None) => !every.is_zero() || !k.begun,
                    (Some(State::Offline), Some(w)) => {
                        !every.is_zero() && w >= every.min(RETRY_OFFLINE)
                    }
                    (_, Some(w)) => !every.is_zero() && w >= every,
                }
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    async fn sync(&self, id: &str, mode: Mode) {
        let _turn = self.turn.lock().await;
        let Ok(known) = self.known(id) else { return };
        if !self.is_open() {
            self.live(id, |l| l.running = false);
            return;
        }
        self.live(id, |l| {
            l.running = true;
            l.trouble = None;
            (l.done_bytes, l.total_bytes) = (0, 0);
        });
        let result = self.sync_once(id, &known, mode).await;
        let folder = self.folder(&known.name);
        let (files, count, conflicts) = tokio::task::spawn_blocking(move || survey(&folder))
            .await
            .unwrap_or_default();
        let still_open = self.is_open();
        self.live(id, |l| {
            l.running = false;
            l.tried = Some(Instant::now());
            l.files = files;
            l.conflict_count = count;
            l.conflicts = conflicts;
            l.trouble = match result {
                Ok(()) => None,
                Err(_) if !still_open => None, // stopped because the vault locked
                Err(t) => {
                    tracing::warn!(id, state = ?t.0, "sync didn't finish");
                    Some(t)
                }
            };
        });
    }

    async fn sync_once(&self, id: &str, known: &Known, mode: Mode) -> Result<(), (State, String)> {
        let internal = |e: anyhow::Error| (State::Failed, format!("{e:#}"));
        let mode = if known.begun { mode } else { Mode::Fresh };
        let folder = self.folder(&known.name);
        let count = folder.clone();
        let (files, ..) = tokio::task::spawn_blocking(move || survey(&count))
            .await
            .unwrap_or_default();
        // Written once: a new date would make every sync copy it again.
        let marker = folder.join(sync::MARKER);
        if std::fs::symlink_metadata(&marker).is_err() {
            self.run(
                "write",
                "/usr/bin/dd",
                &[&format!("of={}", marker.display()), "status=none"],
                Some(sync::MARKER_TEXT.as_bytes()),
                ASK_LIMIT,
            )
            .await
            .map_err(internal)?;
        }
        let private = self.private().display().to_string();
        let args = sync::sync_args(&folder.display().to_string(), &private, id, files, mode);
        let mut child = self
            .engine_command("run", id, &args)
            .and_then(|mut c| Ok(c.spawn()?))
            .map_err(internal)?;
        let mut log = BufReader::new(child.stderr.take().expect("piped"));
        let mut digest = Digest::default();
        let run = async {
            let mut line = Vec::new();
            loop {
                line.clear();
                match log.read_until(b'\n', &mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        digest.line(&String::from_utf8_lossy(&line));
                        let (done, total) = (digest.done_bytes, digest.total_bytes);
                        self.live(id, |l| (l.done_bytes, l.total_bytes) = (done, total));
                    }
                }
            }
            child.wait().await
        };
        let ended = tokio::select! {
            r = tokio::time::timeout(RUN_LIMIT, run) => r,
            () = self.card_nearly_full() => {
                system::run("/usr/bin/systemctl", &["stop", "sidecar-sync-run.service"]).await.ok();
                return Err((State::Failed, "The Sidecar's card is almost full, so syncing stopped.".into()));
            }
        };
        match ended {
            Ok(Ok(status)) if status.success() => self
                .save(|s| {
                    if let Some(k) = s.connections.get_mut(id) {
                        k.begun = true;
                        k.last_ok = Some(now());
                    }
                })
                .map_err(internal),
            Ok(_) => Err(digest.verdict(known.kind)),
            Err(_) => {
                system::run("/usr/bin/systemctl", &["stop", "sidecar-sync-run.service"])
                    .await
                    .ok();
                Err((
                    State::Failed,
                    "The sync took more than a day, so it was stopped.".into(),
                ))
            }
        }
    }

    async fn card_nearly_full(&self) {
        while system::free_bytes(&self.engines).is_none_or(|free| free > SPARE_BYTES) {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    fn start_sync(self: &Arc<Self>, id: &str, mode: Mode) -> Result<()> {
        if !self.is_open() {
            bail!(LOCKED);
        }
        self.known(id)?;
        if self
            .inner
            .lock()
            .unwrap()
            .live
            .get(id)
            .is_some_and(|l| l.running)
        {
            return Ok(());
        }
        // Shown at once, also while another one is still running.
        self.live(id, |l| {
            l.running = true;
            l.trouble = None;
        });
        let (me, id) = (self.clone(), id.to_string());
        tokio::spawn(async move { me.sync(&id, mode).await });
        Ok(())
    }

    // ------------------------------------------------------------------------------ requests

    async fn status(&self) -> Status {
        let inner = self.inner.lock().unwrap();
        let connections = inner
            .saved
            .connections
            .iter()
            .map(|(id, k)| {
                let l = inner.live.get(id).cloned().unwrap_or_default();
                let (state, message) = match (l.running, l.trouble) {
                    (true, _) => (State::Syncing, None),
                    (false, Some((s, m))) => (s, Some(m)),
                    (false, None) => (State::Idle, None),
                };
                Connection {
                    id: id.clone(),
                    name: k.name.clone(),
                    kind: k.kind,
                    place: k.place.clone(),
                    encrypted: k.encryption_key.is_some(),
                    state,
                    message,
                    last_ok: k.last_ok,
                    files: l.files,
                    done_bytes: l.done_bytes,
                    total_bytes: l.total_bytes,
                    conflicts: l.conflicts,
                    conflict_count: l.conflict_count,
                }
            })
            .collect();
        Status {
            engine: inner.engine.clone(),
            open: inner.open,
            problem: inner.problem.clone(),
            every_minutes: inner.saved.every_minutes,
            keep_running: inner.saved.keep_running,
            metered: inner.metered,
            public_key: inner.public_key.clone(),
            connections,
            leftovers: if inner.open {
                self.leftovers(&inner.saved)
            } else {
                Vec::new()
            },
        }
    }

    /// `key` opens the Synced folder; without it the vault is locked.
    pub async fn perform(
        self: &Arc<Self>,
        req: SyncRequest,
        key: Option<Zeroizing<[u8; fscrypt::KEY_LEN]>>,
    ) -> Result<Option<SyncResponse>> {
        match req {
            SyncRequest::Status => return Ok(Some(SyncResponse::Status(self.status().await))),
            SyncRequest::TurnOn => self.turn_on(key).await?,
            SyncRequest::TurnOff => self.turn_off().await?,
            SyncRequest::CheckServer { host, port } => {
                let fingerprint = self.check_server(&host, port).await?;
                return Ok(Some(SyncResponse::Server { fingerprint }));
            }
            SyncRequest::Connect { connection } => self.connect(&connection).await?,
            SyncRequest::SignIn { connection } => {
                let url = self.begin_sign_in(&connection).await?;
                return Ok(Some(SyncResponse::Open { url }));
            }
            SyncRequest::FinishSignIn { address } => self.finish_sign_in(&address).await?,
            SyncRequest::SyncNow {
                id,
                allow_deletions,
            } => {
                let mode = if allow_deletions {
                    Mode::AllowDeletions
                } else {
                    Mode::Normal
                };
                self.start_sync(&id, mode)?;
            }
            SyncRequest::StartOver { id } => self.start_sync(&id, Mode::Fresh)?,
            SyncRequest::Disconnect { id, delete_files } => {
                self.disconnect(&id, delete_files).await?;
            }
            SyncRequest::DeleteLeftover { name } => self.delete_leftover(&name).await?,
            SyncRequest::ShowKey { id } => {
                let key = self
                    .known(&id)?
                    .encryption_key
                    .context("that connection isn't encrypted")?;
                return Ok(Some(SyncResponse::Key { key }));
            }
            SyncRequest::SetOptions {
                every_minutes,
                keep_running,
            } => {
                if every_minutes.is_some_and(|m| !sync::INTERVALS.contains(&m)) {
                    bail!("that isn't one of the choices");
                }
                self.save(|s| {
                    s.every_minutes = every_minutes.unwrap_or(s.every_minutes);
                    s.keep_running = keep_running.unwrap_or(s.keep_running);
                })?;
                self.wake.notify_one();
            }
        }
        Ok(None)
    }
}

/// Files in a folder, and the second versions among them. Doesn't follow links.
fn survey(root: &Path) -> (u64, u64, Vec<String>) {
    let (mut files, mut conflicts, mut shown) = (0, 0, Vec::new());
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                todo.push(e.path());
            } else if kind.is_file() {
                let name = e.file_name();
                if name == sync::MARKER {
                    continue;
                }
                files += 1;
                if sync::is_conflict(&name.to_string_lossy()) {
                    conflicts += 1;
                    if shown.len() < SHOWN_CONFLICTS {
                        let path = e.path();
                        let below = path.strip_prefix(root).unwrap_or(&path);
                        shown.push(below.to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    shown.sort();
    (files, conflicts, shown)
}

/// NetworkManager's word on whether data is counted: 1 is yes, 3 is probably.
async fn metered() -> bool {
    let nm = "org.freedesktop.NetworkManager";
    system::run(
        "/usr/bin/busctl",
        &[
            "get-property",
            nm,
            "/org/freedesktop/NetworkManager",
            nm,
            "Metered",
        ],
    )
    .await
    .is_ok_and(|v| matches!(v.trim(), "u 1" | "u 3"))
}

/// A GET to the engine's sign-in listener on this Sidecar. Returns the answer's head.
async fn visit(path: &str) -> Result<String> {
    let ask = async {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", sync::SIGN_IN_PORT)).await?;
        let req = format!(
            "GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{}\r\n\r\n",
            sync::SIGN_IN_PORT
        );
        s.write_all(req.as_bytes()).await?;
        let mut out = Vec::new();
        s.take(100_000).read_to_end(&mut out).await?;
        std::io::Result::Ok(String::from_utf8_lossy(&out).into_owned())
    };
    Ok(tokio::time::timeout(Duration::from_secs(40), ask).await??)
}

fn getrandom(buf: &mut [u8]) {
    // SAFETY: valid pointer and length; 20 bytes never come back short.
    let n = unsafe { libc::getrandom(buf.as_mut_ptr().cast(), buf.len(), 0) };
    assert_eq!(n, buf.len() as isize, "no randomness");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surveys_a_folder() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("a")).unwrap();
        for f in ["x.txt", "a/x.conflict1.txt", ".sidecar-sync"] {
            std::fs::write(t.path().join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink("/", t.path().join("link")).unwrap();
        assert_eq!(survey(t.path()), (2, 1, vec!["a/x.conflict1.txt".into()]));
    }

    #[test]
    fn what_is_due() {
        let t = tempfile::tempdir().unwrap();
        let s = Syncer::new(t.path());
        let known = |begun| Known {
            name: "Home".into(),
            kind: Kind::Ssh,
            place: String::new(),
            encryption_key: None,
            begun,
            last_ok: None,
        };
        s.inner
            .lock()
            .unwrap()
            .saved
            .connections
            .insert("c1".into(), known(true));
        assert_eq!(s.due(), ["c1"]);
        s.live("c1", |l| l.tried = Some(Instant::now()));
        assert!(s.due().is_empty(), "just tried");
        s.live("c1", |l| {
            (l.tried, l.trouble) = (None, Some((State::Held, String::new())))
        });
        assert!(s.due().is_empty(), "waits for the owner");
        s.inner.lock().unwrap().saved.every_minutes = 0;
        s.live("c1", |l| l.trouble = None);
        assert!(s.due().is_empty(), "only when asked");
        s.inner
            .lock()
            .unwrap()
            .saved
            .connections
            .insert("c2".into(), known(false));
        assert_eq!(s.due(), ["c2"], "the first sync still happens");
    }
}
