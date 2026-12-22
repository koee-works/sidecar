//! The manager: keeps track of installed add-ons and applies what `render` writes.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sidecar_addons::manifest::{Manifest, Network};
use sidecar_addons::proto::{AddonInfo, Overview, Request, Response, SettingInfo, State};
use sidecar_addons::render::{self, Place, Rule};
use zeroize::Zeroizing;

use crate::{fscrypt, system};

const UNIT_DIR: &str = "/run/systemd/system";
const CADDY_DIR: &str = "/etc/caddy/addons";
const CADDYFILE: &str = "/etc/caddy/Caddyfile";
/// There while a Sidecar update may still be rolled back.
const UPDATE_TRIAL: &str = "/var/lib/sidecar-update/trial.json";
/// Room to leave on the card after a download.
const SPARE_BYTES: u64 = 1_000_000_000;
/// How long an add-on's page may take to answer after its container started.
const READY_LIMIT: Duration = Duration::from_secs(180);

/// One installed add-on, as saved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub slot: u32,
    /// The build that was downloaded. A newer Sidecar can bring a newer one.
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub keep_running: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    installed: BTreeMap<String, Installed>,
    /// Removed add-ons whose data was kept, with their slot (it decides who owns the data).
    #[serde(default)]
    kept: BTreeMap<String, u32>,
}

impl Saved {
    /// The slot an add-on had before, or the lowest free one.
    fn slot_for(&self, id: &str) -> Option<u32> {
        if let Some(s) = self.kept.get(id) {
            return Some(*s);
        }
        (0..render::MAX_SLOTS).find(|s| {
            self.installed.values().all(|i| i.slot != *s) && self.kept.values().all(|k| k != s)
        })
    }
}

/// What happened last, for the page. Not saved.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Progress {
    Installing,
    Starting,
    Failed(String),
}

type MasterKey = Zeroizing<[u8; 32]>;

pub struct Manager {
    state_dir: PathBuf,
    domain: String,
    catalog: Vec<Manifest>,
    saved: Mutex<Saved>,
    progress: Mutex<HashMap<String, Progress>>,
    key: Mutex<Option<MasterKey>>,
    /// One change at a time: installs, starts and stops never overlap.
    turn: tokio::sync::Mutex<()>,
}

/// How an add-on looks to the dashboard.
pub fn describe(
    m: &Manifest,
    installed: Option<&Installed>,
    state: State,
    error: Option<String>,
    has_kept_data: bool,
) -> AddonInfo {
    AddonInfo {
        id: m.id.clone(),
        name: m.name.clone(),
        summary: m.summary.clone(),
        icon: m.icon.clone(),
        version: m.version.clone(),
        website: m.website.clone(),
        download_mb: m.download_mb,
        memory_mb: m.needs.memory_mb,
        network: m.needs.network,
        folders: m.folders.iter().map(|f| f.name.clone()).collect(),
        settings: m
            .settings
            .iter()
            .map(|s| SettingInfo {
                key: s.key.clone(),
                label: s.label.clone(),
                value: installed
                    .and_then(|i| i.settings.get(&s.key))
                    .filter(|v| s.allows(v))
                    .unwrap_or(&s.default)
                    .clone(),
                choices: s.choices.clone(),
            })
            .collect(),
        state,
        error,
        keep_running: installed.is_some_and(|i| i.keep_running),
        has_kept_data,
    }
}

/// Each add-on's folder has its own key, so one can stay open while the others close.
fn folder_key(master: &[u8; 32], id: &str) -> Zeroizing<[u8; fscrypt::KEY_LEN]> {
    let mut out = Zeroizing::new([0u8; fscrypt::KEY_LEN]);
    Hkdf::<Sha256>::new(None, master)
        .expand(
            format!("sidecar add-on folder: {id}").as_bytes(),
            &mut out[..],
        )
        .expect("64 bytes is a valid length");
    out
}

fn parse_key(hex: &str) -> Option<MasterKey> {
    let mut out = Zeroizing::new([0u8; 32]);
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

impl Manager {
    pub fn load(state_dir: &Path, domain: &str) -> Result<Arc<Self>> {
        std::fs::create_dir_all(state_dir.join("images"))?;
        std::fs::create_dir_all(state_dir.join("data"))?;
        let saved = match std::fs::read(state_dir.join("state.json")) {
            Ok(raw) => serde_json::from_slice(&raw).context("the add-on list is damaged")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Arc::new(Manager {
            state_dir: state_dir.into(),
            domain: domain.into(),
            catalog: sidecar_addons::catalog(),
            saved: Mutex::new(saved),
            progress: Mutex::default(),
            key: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        }))
    }

    /// After a boot or a restart of the manager: rules first. Add-ons wait for the vault.
    pub async fn startup(&self) {
        if let Err(e) = self.load_firewall(None).await {
            tracing::error!("could not load the add-on firewall: {e:#}");
        }
        if let Err(e) = self.write_sites().await {
            tracing::error!("could not update the front door: {e:#}");
        }
        // This manager holds no key yet. Anything still running from before it restarted stops
        // until sidecar-web says the vault is open.
        if let Err(e) = self.lock().await {
            tracing::error!("could not close add-on folders: {e:#}");
        }
    }

    pub async fn perform(self: &Arc<Self>, req: Request) -> Response {
        let result = match req {
            Request::List => return Response::Addons(self.overview().await),
            Request::Unlock { key } => match parse_key(&key) {
                Some(k) => {
                    drop(Zeroizing::new(key));
                    self.unlock(k);
                    Ok(())
                }
                None => Err(anyhow::anyhow!("that isn't a key")),
            },
            Request::Lock => self.lock().await,
            Request::Install { id } => self.install(&id),
            Request::Remove { id, delete_data } => self.remove(&id, delete_data).await,
            Request::SetOptions {
                id,
                settings,
                keep_running,
            } => self.set_options(&id, settings, keep_running).await,
        };
        match result {
            Ok(()) => Response::Done,
            Err(e) => {
                tracing::warn!("{e:#}");
                Response::Error {
                    message: format!("{e:#}"),
                }
            }
        }
    }

    fn manifest(&self, id: &str) -> Result<&Manifest> {
        self.catalog
            .iter()
            .find(|m| m.id == id)
            .context("there's no add-on by that name")
    }

    fn installed(&self, id: &str) -> Option<Installed> {
        self.saved.lock().unwrap().installed.get(id).cloned()
    }

    fn set_progress(&self, id: &str, p: Option<Progress>) {
        let mut all = self.progress.lock().unwrap();
        match p {
            Some(p) => all.insert(id.into(), p),
            None => all.remove(id),
        };
    }

    fn save(&self, change: impl FnOnce(&mut Saved)) -> Result<()> {
        let mut saved = self.saved.lock().unwrap();
        let mut next = saved.clone();
        change(&mut next);
        let tmp = self.state_dir.join("state.json.new");
        let f = std::fs::File::create(&tmp)?;
        serde_json::to_writer_pretty(&f, &next)?;
        f.sync_all()?;
        std::fs::rename(&tmp, self.state_dir.join("state.json"))?;
        *saved = next;
        Ok(())
    }

    async fn overview(&self) -> Overview {
        let saved = self.saved.lock().unwrap().clone();
        let progress = self.progress.lock().unwrap().clone();
        let mut addons = Vec::new();
        for m in &self.catalog {
            let installed = saved.installed.get(&m.id);
            let (state, error) = match (progress.get(&m.id), installed) {
                (Some(Progress::Installing), _) => (State::Installing, None),
                (Some(Progress::Failed(e)), _) => (State::Failed, Some(e.clone())),
                (Some(Progress::Starting), _) => (State::Starting, None),
                (None, None) => (State::Available, None),
                (None, Some(i)) => {
                    if system::answers(self.place(m, i.slot).port()).await {
                        (State::Running, None)
                    } else if self.key.lock().unwrap().is_some() {
                        (
                            State::Failed,
                            Some(format!("{} stopped by itself.", m.name)),
                        )
                    } else {
                        (State::Stopped, None)
                    }
                }
            };
            addons.push(describe(
                m,
                installed,
                state,
                error,
                saved.kept.contains_key(&m.id),
            ));
        }
        Overview {
            unlocked: self.key.lock().unwrap().is_some(),
            memory_limits: system::memory_limits(),
            addons,
        }
    }

    fn place(&self, m: &Manifest, slot: u32) -> Place {
        Place {
            slot,
            uid: system::uid_of(&render::user(&m.id)).unwrap_or(u32::MAX - 1),
            state_dir: self.state_dir.clone(),
        }
    }

    // ------------------------------------------------------------------- lock and unlock

    fn unlock(self: &Arc<Self>, key: MasterKey) {
        *self.key.lock().unwrap() = Some(key);
        let ids: Vec<_> = self
            .saved
            .lock()
            .unwrap()
            .installed
            .keys()
            .cloned()
            .collect();
        for id in ids {
            self.spawn_start(id);
        }
    }

    async fn lock(&self) -> Result<()> {
        // Forget the key before anything slow, so a start in line behind us gives up.
        *self.key.lock().unwrap() = None;
        let _turn = self.turn.lock().await;
        let all = self.saved.lock().unwrap().installed.clone();
        let mut problem = None;
        for (id, i) in all {
            if i.keep_running {
                continue;
            }
            if let Err(e) = self.stop(&id).await {
                tracing::error!(id, "could not lock: {e:#}");
                problem = Some(e);
            }
            self.set_progress(&id, None);
        }
        problem.map_or(Ok(()), Err)
    }

    /// Stops the container, then closes its folder (in that order: files a running add-on
    /// holds open stay readable).
    async fn stop(&self, id: &str) -> Result<()> {
        let unit = render::unit(id);
        if Path::new(UNIT_DIR).join(&unit).exists() {
            system::run("/usr/bin/systemctl", &["stop", &unit]).await?;
        }
        let dir = render::data(&self.state_dir, id);
        if !dir.exists() {
            return Ok(());
        }
        // Uploads or a listing from the Files page may hold a file for a moment longer.
        for _ in 0..20 {
            if fscrypt::close(&dir).context("closing the add-on's folder")? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        bail!("some of {id}'s files are still in use, so they stay readable for now")
    }

    fn spawn_start(self: &Arc<Self>, id: String) {
        self.set_progress(&id, Some(Progress::Starting));
        let me = self.clone();
        tokio::spawn(async move {
            let _turn = me.turn.lock().await;
            let result = me.start(&id).await;
            me.finish(&id, result);
        });
    }

    fn finish(&self, id: &str, result: Result<()>) {
        match result {
            Ok(()) => self.set_progress(id, None),
            Err(e) => {
                tracing::error!(id, "add-on failed: {e:#}");
                self.set_progress(id, Some(Progress::Failed(format!("{e:#}"))));
            }
        }
    }

    /// Opens the folder, applies the limits, starts the container and waits for its page.
    /// The caller holds the turn.
    async fn start(&self, id: &str) -> Result<()> {
        let m = self.manifest(id)?;
        let Some(installed) = self.installed(id) else {
            return Ok(());
        };
        let Some(key) = self.key.lock().unwrap().clone() else {
            return Ok(()); // locked again meanwhile
        };
        self.open_folder(m, &key).await?;
        let mut m = m.clone();
        if installed.image != m.image {
            m.image = self.update(&m, &installed).await?;
        }
        let m = &m;
        // Never start one the firewall doesn't cover.
        self.load_firewall(None).await?;
        let place = self.place(m, installed.slot);
        let unit = render::unit(id);
        let text = render::service(m, &place, &installed.settings);
        let path = Path::new(UNIT_DIR).join(&unit);
        let changed = std::fs::read_to_string(&path).ok().as_deref() != Some(&text);
        if changed {
            std::fs::create_dir_all(UNIT_DIR)?;
            std::fs::write(&path, &text)?;
            system::run("/usr/bin/systemctl", &["daemon-reload"]).await?;
        }
        let verb = if changed { "restart" } else { "start" };
        system::run("/usr/bin/systemctl", &["reset-failed", &unit])
            .await
            .ok();
        if let Err(e) = system::run("/usr/bin/systemctl", &[verb, &unit]).await {
            tracing::error!(id, "{e:#}");
            // Don't let systemd keep trying behind a "failed" on the page.
            system::run("/usr/bin/systemctl", &["stop", &unit])
                .await
                .ok();
            bail!("{} didn't start. The Sidecar's log says why", m.name);
        }
        let deadline = tokio::time::Instant::now() + READY_LIMIT;
        while !system::answers(place.port()).await {
            if tokio::time::Instant::now() > deadline {
                bail!("{} started, but its page doesn't answer", m.name);
            }
            if self.key.lock().unwrap().is_none() {
                return Ok(()); // lock() is waiting for its turn to stop it
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        tracing::info!(id, "add-on running");
        Ok(())
    }

    /// A Sidecar update brought a newer build: downloads it and drops the old one. Without
    /// internet the old one runs on, and the next start tries again. Returns the build to run.
    async fn update(&self, m: &Manifest, installed: &Installed) -> Result<String> {
        self.load_firewall(Some((m, installed.slot))).await?;
        if let Err(e) = self.pull(m).await {
            tracing::warn!(id = m.id, "no update for now: {e:#}");
            return Ok(installed.image.clone());
        }
        self.save(|s| {
            if let Some(i) = s.installed.get_mut(&m.id) {
                i.image = m.image.clone();
            }
        })?;
        let old = ["image", "rm", "--force", "--ignore", &installed.image];
        if let Err(e) = self.podman(m, &old).await {
            tracing::warn!(id = m.id, "the old version is still on the card: {e:#}");
        }
        Ok(m.image.clone())
    }

    /// Opens (or creates) the add-on's encrypted folder. `sidecar` owns the way in and the
    /// folders the owner fills; the add-on's account owns only `app`.
    async fn open_folder(&self, m: &Manifest, master: &MasterKey) -> Result<()> {
        let dir = render::data(&self.state_dir, &m.id);
        let user = render::user(&m.id);
        let key = folder_key(master, &m.id);
        if !dir.exists() {
            std::fs::create_dir(&dir)?;
        }
        let mut id = fscrypt::add_key(&dir, &key);
        if matches!(&id, Err(e) if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOTTY)))
        {
            self.enable_encryption(&dir).await?;
            id = fscrypt::add_key(&dir, &key);
        }
        let id = id.context("opening the add-on's encrypted folder")?;
        match fscrypt::key_of(&dir)? {
            Some(k) if k == id => {}
            Some(_) => bail!("{}'s data belongs to a different vault", m.name),
            None => {
                if std::fs::read_dir(&dir)?.next().is_some() {
                    bail!("{}'s folder isn't encrypted", m.name);
                }
                if !fscrypt::encrypt_empty(&dir, id)? {
                    bail!("this Sidecar's card can't hold encrypted folders");
                }
            }
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750))?;
        system::chown(&dir, &format!("sidecar:{user}")).await?;
        let folders = dir.join("folders");
        let mut make = vec![
            (dir.join("app"), 0o700, format!("{user}:{user}")),
            (folders.clone(), 0o755, "sidecar:sidecar".to_string()),
        ];
        for f in &m.folders {
            make.push((folders.join(&f.name), 0o755, "sidecar:sidecar".into()));
        }
        for (path, mode, owner) in make {
            if !path.exists() {
                std::fs::create_dir(&path)?;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
                system::chown(&path, &owner).await?;
            }
        }
        Ok(())
    }

    /// Switches on ext4's encryption feature. Existing files aren't touched.
    async fn enable_encryption(&self, dir: &Path) -> Result<()> {
        let dir = dir.to_str().context("odd path")?;
        let out = system::run(
            "/usr/bin/findmnt",
            &["--noheadings", "--output=FSTYPE,SOURCE", "--target", dir],
        )
        .await?;
        let mut words = out.split_whitespace();
        let (Some("ext4"), Some(device)) = (words.next(), words.next()) else {
            bail!("encrypted folders need an ext4 card or drive");
        };
        tracing::info!(device, "switching on folder encryption");
        system::run("/usr/sbin/tune2fs", &["-O", "encrypt", device])
            .await
            .context("switching on folder encryption")?;
        Ok(())
    }

    // --------------------------------------------------------------- install and remove

    fn install(self: &Arc<Self>, id: &str) -> Result<()> {
        let m = self.manifest(id)?;
        if self.installed(id).is_some() {
            // Trying again after a failure.
            if self.key.lock().unwrap().is_none() {
                bail!("unlock the vault first");
            }
            self.spawn_start(id.to_string());
            return Ok(());
        }
        if self.key.lock().unwrap().is_none() {
            bail!("unlock the vault first");
        }
        {
            let mut p = self.progress.lock().unwrap();
            if p.get(id) == Some(&Progress::Installing) {
                return Ok(());
            }
            p.insert(id.into(), Progress::Installing);
        }
        // A system update still being checked may be rolled back, with /etc as it was before.
        if Path::new(UPDATE_TRIAL).exists() {
            self.set_progress(id, None);
            bail!("Sidecar is finishing an update. Try again in a few minutes");
        }
        // The download plus the same again (or more) unpacked.
        let need = u64::from(m.download_mb) * 1_000_000 * 4 + SPARE_BYTES;
        if system::free_bytes(&self.state_dir).is_some_and(|free| free < need) {
            self.set_progress(id, None);
            bail!(
                "{} needs {} MB free on the Sidecar",
                m.name,
                need / 1_000_000
            );
        }
        let me = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let _turn = me.turn.lock().await;
            let result = me.do_install(&id).await;
            me.finish(&id, result);
        });
        Ok(())
    }

    async fn do_install(&self, id: &str) -> Result<()> {
        let m = self.manifest(id)?;
        let slot = self
            .saved
            .lock()
            .unwrap()
            .slot_for(id)
            .context("too many add-ons")?;
        self.make_account(m, slot).await?;
        let pulled = async {
            // While downloading, its account may reach the internet (and nothing nearby).
            self.load_firewall(Some((m, slot))).await?;
            self.pull(m).await
        }
        .await;
        if let Err(e) = pulled {
            self.remove_account(id).await.ok();
            self.load_firewall(None).await.ok();
            return Err(e);
        }
        self.save(|s| {
            s.kept.remove(id);
            s.installed.insert(
                id.into(),
                Installed {
                    slot,
                    image: m.image.clone(),
                    ..Default::default()
                },
            );
        })?;
        self.write_sites().await?;
        self.start(id).await
    }

    async fn make_account(&self, m: &Manifest, slot: u32) -> Result<()> {
        let user = render::user(&m.id);
        let home = render::home(&self.state_dir, &m.id);
        let home_s = home.to_str().context("odd path")?;
        if system::uid_of(&user).is_none() {
            system::run(
                "/usr/sbin/useradd",
                &[
                    "--system",
                    "--user-group",
                    "--no-create-home",
                    "--home-dir",
                    home_s,
                    "--shell",
                    "/usr/sbin/nologin",
                    &user,
                ],
            )
            .await?;
            // User ids for inside the container.
            let first = self.place(m, slot).first_subuid();
            let range = format!("{first}-{}", first + render::SUBUIDS - 1);
            system::run(
                "/usr/sbin/usermod",
                &["--add-subuids", &range, "--add-subgids", &range, &user],
            )
            .await?;
        }
        if !home.exists() {
            std::fs::create_dir(&home)?;
        }
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
        system::chown(&home, &format!("{user}:{user}")).await
    }

    /// Downloads the exact build the manifest names.
    async fn pull(&self, m: &Manifest) -> Result<()> {
        self.podman(m, &["pull", "--quiet", &m.image])
            .await
            .with_context(|| {
                format!(
                    "couldn't download {}. Check the Sidecar's internet connection",
                    m.name
                )
            })
    }

    /// Runs Podman as the add-on's account. In a unit of its own, so nothing of it is left
    /// running (or sees this process's files) when the add-on starts.
    async fn podman(&self, m: &Manifest, podman_args: &[&str]) -> Result<()> {
        let user = render::user(&m.id);
        let runtime = render::runtime_dir(system::uid_of(&user).context("its account is missing")?);
        let home = render::home(&self.state_dir, &m.id);
        let home = home.to_str().context("odd path")?;
        let options = [
            format!("--unit=sidecar-addon-{}-download", m.id),
            format!("--property=User={user}"),
            format!("--property=Group={user}"),
            format!("--property=WorkingDirectory={home}"),
            format!("--property=RuntimeDirectory={runtime}"),
            format!("--setenv=HOME={home}"),
            format!("--setenv=XDG_RUNTIME_DIR=/run/{runtime}"),
        ];
        let mut args = vec![
            "--quiet",
            "--wait",
            "--pipe",
            "--collect",
            "--property=RuntimeDirectoryMode=0700",
        ];
        args.extend(options.iter().map(String::as_str));
        args.push("/usr/bin/podman");
        args.extend(render::PODMAN_FLAGS.split(' '));
        args.extend(podman_args);
        system::run_for(
            "/usr/bin/systemd-run",
            &args,
            None,
            Duration::from_secs(1800),
        )
        .await
        .map(drop)
    }

    async fn remove(&self, id: &str, delete_data: bool) -> Result<()> {
        self.manifest(id)?;
        let _turn = self.turn.lock().await;
        let installed = self.installed(id);
        let slot = match &installed {
            Some(i) => i.slot,
            None => match self.saved.lock().unwrap().kept.get(id) {
                Some(s) => *s,
                None => {
                    drop(_turn);
                    self.set_progress(id, None);
                    return Ok(());
                }
            },
        };
        self.stop(id).await?;
        self.save(|s| {
            s.installed.remove(id);
            if delete_data {
                s.kept.remove(id);
            } else {
                s.kept.insert(id.into(), slot);
            }
        })?;
        self.set_progress(id, None);
        let unit = Path::new(UNIT_DIR).join(render::unit(id));
        if unit.exists() {
            std::fs::remove_file(unit)?;
            system::run("/usr/bin/systemctl", &["daemon-reload"]).await?;
        }
        self.write_sites().await?;
        let home = render::home(&self.state_dir, id);
        if home.exists() {
            std::fs::remove_dir_all(&home).context("removing the add-on's program")?;
        }
        if delete_data {
            // Works while locked too: names are ciphertext then, but can still be removed.
            let data = render::data(&self.state_dir, id);
            if data.exists() {
                std::fs::remove_dir_all(&data).context("erasing the add-on's data")?;
            }
            // With kept data the account stays, since it owns the files.
            self.remove_account(id).await?;
        }
        self.load_firewall(None).await
    }

    async fn remove_account(&self, id: &str) -> Result<()> {
        let kept = self.saved.lock().unwrap().kept.contains_key(id);
        let user = render::user(id);
        if !kept && system::uid_of(&user).is_some() {
            system::run("/usr/sbin/userdel", &[&user]).await?;
        }
        Ok(())
    }

    async fn set_options(
        self: &Arc<Self>,
        id: &str,
        settings: BTreeMap<String, String>,
        keep_running: Option<bool>,
    ) -> Result<()> {
        let m = self.manifest(id)?;
        let before = self.installed(id).context("that add-on isn't installed")?;
        for (k, v) in &settings {
            if !m.setting(k).is_some_and(|s| s.allows(v)) {
                bail!("that isn't one of the choices");
            }
        }
        let mut after = before.clone();
        after.settings.extend(settings);
        after.keep_running = keep_running.unwrap_or(before.keep_running);
        if after == before {
            return Ok(());
        }
        let restart = after.settings != before.settings;
        let close = before.keep_running && !after.keep_running;
        self.save(|s| {
            s.installed.insert(id.into(), after);
        })?;
        let unlocked = self.key.lock().unwrap().is_some();
        if restart && unlocked {
            self.spawn_start(id.to_string());
        } else if close && !unlocked {
            let _turn = self.turn.lock().await;
            self.stop(id).await?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ front door and firewall

    /// Writes one site per installed add-on and tells Caddy when something changed.
    async fn write_sites(&self) -> Result<()> {
        let dir = Path::new(CADDY_DIR);
        std::fs::create_dir_all(dir)?;
        let installed = self.saved.lock().unwrap().installed.clone();
        let mut changed = false;
        for m in &self.catalog {
            let path = dir.join(format!("{}.caddy", m.id));
            let old = std::fs::read_to_string(&path).ok();
            let new = installed
                .get(&m.id)
                .map(|i| render::caddy_site(m, &self.place(m, i.slot), &self.domain));
            if old == new {
                continue;
            }
            changed = true;
            match new {
                Some(text) => std::fs::write(&path, text)?,
                None => std::fs::remove_file(&path)?,
            }
        }
        if changed {
            // Through Caddy's own command: `systemctl reload` fails when Caddy isn't up yet,
            // and then it reads the new files when it starts anyway.
            if system::run("/usr/bin/systemctl", &["is-active", "--quiet", "caddy"])
                .await
                .is_ok()
            {
                system::run(
                    "/usr/bin/caddy",
                    &["reload", "--config", CADDYFILE, "--adapter", "caddyfile"],
                )
                .await
                .context("the front door refused the add-on's page")?;
            }
        }
        Ok(())
    }

    /// Replaces the add-on rules. `downloading` gets the internet for the moment.
    async fn load_firewall(&self, downloading: Option<(&Manifest, u32)>) -> Result<()> {
        let installed = self.saved.lock().unwrap().installed.clone();
        let mut rules = Vec::new();
        for m in &self.catalog {
            let (slot, network) = match (&downloading, installed.get(&m.id)) {
                (Some((d, slot)), _) if d.id == m.id => (*slot, Network::Internet),
                (_, Some(i)) => (i.slot, m.needs.network),
                _ => continue,
            };
            let user = render::user(&m.id);
            let uid = system::uid_of(&user)
                .with_context(|| format!("the Linux account {user} is missing"))?;
            rules.push(Rule {
                id: m.id.clone(),
                uid,
                first_subuid: self.place(m, slot).first_subuid(),
                network,
            });
        }
        system::run_for(
            "/usr/sbin/nft",
            &["-f", "-"],
            Some(&render::firewall(&rules)),
            Duration::from_secs(20),
        )
        .await
        .context("loading the add-on firewall")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_reused_but_not_shared() {
        let mut s = Saved::default();
        assert_eq!(s.slot_for("a-one"), Some(0));
        s.installed.insert("a-one".into(), Installed::default());
        s.kept.insert("b-two".into(), 1);
        assert_eq!(s.slot_for("c-three"), Some(2));
        assert_eq!(s.slot_for("b-two"), Some(1), "its data is still there");
    }

    #[test]
    fn keys() {
        let k = parse_key(&"0a".repeat(32)).unwrap();
        assert_eq!(*k, [10u8; 32]);
        assert!(parse_key("0a").is_none());
        assert!(parse_key(&"zz".repeat(32)).is_none());
        assert!(parse_key(&"é".repeat(32)).is_none());
        assert_ne!(*folder_key(&k, "music"), *folder_key(&k, "calendar"));
    }

    #[test]
    fn list_survives_a_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Manager::load(tmp.path(), "x.example").unwrap();
        m.save(|s| {
            s.installed.insert(
                "music".into(),
                Installed {
                    slot: 3,
                    keep_running: true,
                    ..Default::default()
                },
            );
        })
        .unwrap();
        let again = Manager::load(tmp.path(), "x.example").unwrap();
        assert_eq!(again.installed("music").unwrap().slot, 3);
        // Without the vault's key nothing can be installed.
        assert!(again.install("music").is_err());
        assert!(again.install("../music").is_err());
    }
}
