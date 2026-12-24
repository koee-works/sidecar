//! The manager: keeps track of installed add-ons and applies what `render` writes.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sidecar_addons::manifest::{Manifest, Network};
use sidecar_addons::proto::{AddonInfo, Overview, Request, Response, Review, SettingInfo, State};
use sidecar_addons::render::{self, Place, Rule};
use sidecar_addons::sync;
use zeroize::Zeroizing;

use crate::syncer::Syncer;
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
/// Only one manager change at a time touches an add-on.
const BUSY: &str = "it's still installing or starting. Try again in a moment";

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
    /// Add-ons from a file, kept for as long as they're installed or their data is here.
    #[serde(default)]
    from_file: BTreeMap<String, Manifest>,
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

/// Whether an add-on stays open when the vault locks: the owner's choice, unless the add-on
/// rules it out. Also when it was chosen before an update of the add-on ruled it out.
fn stays_open(m: &Manifest, i: &Installed) -> bool {
    i.keep_running && !m.locks_with_vault
}

/// What happened last, for the page. Not saved.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Progress {
    Installing,
    Starting,
    Failed(String),
    /// An update from a file didn't happen; the version before still runs.
    NotUpdated(String),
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
    sync: Arc<Syncer>,
}

/// How an add-on looks to the dashboard.
pub fn describe(
    m: &Manifest,
    from_file: bool,
    installed: Option<&Installed>,
    state: State,
    error: Option<String>,
    has_kept_data: bool,
) -> AddonInfo {
    AddonInfo {
        id: m.id.clone(),
        from_file,
        name: m.name.clone(),
        summary: m.summary.clone(),
        icon: sidecar_addons::icon_or_default(&m.icon).into(),
        version: m.version.clone(),
        image: m.image.clone(),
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
        keep_running: installed.is_some_and(|i| stays_open(m, i)),
        locks_with_vault: m.locks_with_vault,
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

/// Runs Podman for the add-on, apart from the add-on itself.
fn download_unit(id: &str) -> String {
    format!("sidecar-addon-{id}-download")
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

/// Opens (or creates) a folder encrypted with `key`. `whose` names it in errors.
pub async fn open_encrypted(
    dir: &Path,
    key: &Zeroizing<[u8; fscrypt::KEY_LEN]>,
    whose: &str,
) -> Result<()> {
    if !dir.exists() {
        std::fs::create_dir(dir)?;
    }
    let mut id = fscrypt::add_key(dir, key);
    if matches!(&id, Err(e) if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOTTY))) {
        enable_encryption(dir).await?;
        id = fscrypt::add_key(dir, key);
    }
    let id = id.context("opening the encrypted folder")?;
    match fscrypt::key_of(dir)? {
        Some(k) if k == id => {}
        Some(_) => bail!("{whose}'s data belongs to a different vault"),
        None => {
            if std::fs::read_dir(dir)?.next().is_some() {
                bail!("{whose}'s folder isn't encrypted");
            }
            if !fscrypt::encrypt_empty(dir, id)? {
                bail!("this Sidecar's card can't hold encrypted folders");
            }
        }
    }
    Ok(())
}

/// Switches on ext4's encryption feature. Existing files aren't touched.
async fn enable_encryption(dir: &Path) -> Result<()> {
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
            sync: Syncer::new(state_dir),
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
        tokio::spawn(self.sync.clone().work());
    }

    fn sync_key(&self) -> Option<Zeroizing<[u8; fscrypt::KEY_LEN]>> {
        let key = self.key.lock().unwrap();
        key.as_ref().map(|k| folder_key(k, sync::ID))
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
            Request::ReviewFile { file } => match self.review(&file) {
                Ok(r) => return Response::Review(Box::new(r)),
                Err(e) => Err(e),
            },
            Request::InstallFile { file } => self.install_file(&file),
            Request::Remove { id, delete_data } => self.remove(&id, delete_data).await,
            Request::SetOptions {
                id,
                settings,
                keep_running,
            } => self.set_options(&id, settings, keep_running).await,
            Request::Sync { sync } => match self.sync.perform(sync, self.sync_key()).await {
                Ok(Some(r)) => return Response::Sync { sync: Box::new(r) },
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            },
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

    fn in_catalog(&self, id: &str) -> bool {
        self.catalog.iter().any(|m| m.id == id)
    }

    /// The catalog, then what came from files. If a newer Sidecar brings an add-on by a name
    /// that a file already took, the owner's own stays until it's removed with its data.
    fn manifests(&self) -> Vec<Manifest> {
        let own = self.saved.lock().unwrap().from_file.clone();
        self.catalog
            .iter()
            .filter(|m| !own.contains_key(&m.id))
            .cloned()
            .chain(own.values().cloned())
            .collect()
    }

    fn is_from_file(&self, id: &str) -> bool {
        self.saved.lock().unwrap().from_file.contains_key(id)
    }

    fn manifest(&self, id: &str) -> Result<Manifest> {
        self.manifests()
            .into_iter()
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
        for m in &self.manifests() {
            let installed = saved.installed.get(&m.id);
            let mut notice = None;
            let doing = match progress.get(&m.id) {
                Some(Progress::NotUpdated(e)) => {
                    notice = Some(e.clone());
                    None
                }
                p => p,
            };
            let (state, error) = match (doing, installed) {
                (Some(Progress::Installing), _) => (State::Installing, None),
                (Some(Progress::Failed(e)), _) => (State::Failed, Some(e.clone())),
                (Some(Progress::Starting | Progress::NotUpdated(_)), _) => (State::Starting, None),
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
                saved.from_file.contains_key(&m.id),
                installed,
                state,
                error.or(notice),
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
            domain: self.domain.clone(),
        }
    }

    // ------------------------------------------------------------------- lock and unlock

    fn unlock(self: &Arc<Self>, key: MasterKey) {
        *self.key.lock().unwrap() = Some(key);
        if let Some(key) = self.sync_key() {
            let sync = self.sync.clone();
            tokio::spawn(async move { sync.unlock(key).await });
        }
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
        let synced = self.sync.lock().await;
        if let Err(e) = &synced {
            tracing::error!("could not lock the Synced folder: {e:#}");
        }
        let _turn = self.turn.lock().await;
        let all = self.saved.lock().unwrap().installed.clone();
        let mut problem = synced.err();
        for (id, i) in all {
            if self.manifest(&id).is_ok_and(|m| stays_open(&m, &i)) {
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
        self.stop_container(id).await?;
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

    async fn stop_container(&self, id: &str) -> Result<()> {
        let unit = render::unit(id);
        if Path::new(UNIT_DIR).join(&unit).exists() {
            system::run("/usr/bin/systemctl", &["stop", &unit]).await?;
        }
        Ok(())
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
        let mut m = self.manifest(id)?;
        let Some(installed) = self.installed(id) else {
            return Ok(());
        };
        let Some(key) = self.key.lock().unwrap().clone() else {
            return Ok(()); // locked again meanwhile
        };
        self.open_folder(&m, installed.slot, &key).await?;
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
            let show = ["show", "--property=Result", "--value", &unit];
            let result = system::run("/usr/bin/systemctl", &show).await;
            // Don't let systemd keep trying behind a "failed" on the page.
            system::run("/usr/bin/systemctl", &["stop", &unit])
                .await
                .ok();
            if result.is_ok_and(|r| r.trim() == "oom-kill") {
                bail!(
                    "{} didn't start: it needs more than its {} MB of memory",
                    m.name,
                    m.needs.memory_mb
                );
            }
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
        self.drop_image(m, &installed.image).await;
        Ok(m.image.clone())
    }

    // ----------------------------------------------------------------------- from a file

    /// Reads an add-on file and refuses names it can't have.
    fn read_file(&self, text: &str) -> Result<Manifest> {
        let m = Manifest::parse(text)
            .map_err(|e| anyhow::anyhow!("this file isn't a valid add-on: {e}"))?;
        if m.id == sync::ID {
            bail!("the name \"sync\" belongs to Sidecar's own Synced folder");
        }
        // A file can't pass for a reviewed add-on, or get at its data.
        if self.in_catalog(&m.id) && !self.is_from_file(&m.id) {
            bail!(
                "the name \"{}\" belongs to one of Sidecar's own add-ons. Give this one another id",
                m.id
            );
        }
        Ok(m)
    }

    fn review(&self, text: &str) -> Result<Review> {
        let m = self.read_file(text)?;
        let saved = self.saved.lock().unwrap().clone();
        let kept = saved.kept.contains_key(&m.id);
        let installed = saved.installed.get(&m.id);
        Ok(Review {
            before: saved
                .from_file
                .get(&m.id)
                .filter(|_| installed.is_some() || kept)
                .map(|old| {
                    let state = match installed {
                        Some(_) => State::Stopped,
                        None => State::Available,
                    };
                    describe(old, true, installed, state, None, kept)
                }),
            addon: describe(&m, true, None, State::Available, None, kept),
        })
    }

    fn install_file(self: &Arc<Self>, text: &str) -> Result<()> {
        let m = self.read_file(text)?;
        if let Some(Progress::Installing | Progress::Starting) =
            self.progress.lock().unwrap().get(&m.id)
        {
            bail!(BUSY);
        }
        if self.installed(&m.id).is_none() {
            let before = self.saved.lock().unwrap().from_file.get(&m.id).cloned();
            let id = m.id.clone();
            self.save(|s| {
                s.from_file.insert(id.clone(), m);
            })?;
            let begun = self.install(&id);
            if begun.is_err() {
                // Never got going: don't leave it on the page.
                self.save(|s| {
                    match before {
                        Some(old) => s.from_file.insert(id, old),
                        None => s.from_file.remove(&id),
                    };
                })?;
            }
            return begun;
        }
        self.begin_download(&m)?;
        let me = self.clone();
        tokio::spawn(async move {
            let _turn = me.turn.lock().await;
            let id = m.id.clone();
            match me.replace(m).await {
                Ok(None) => me.set_progress(&id, None),
                Ok(Some(why)) => me.set_progress(&id, Some(Progress::NotUpdated(why))),
                Err(e) => me.finish(&id, Err(e)),
            }
        });
        Ok(())
    }

    /// Puts the add-on from a newer file in place of the installed one, which keeps its data
    /// and settings. If the download fails the old one runs on, and the reason is returned.
    /// The caller holds the turn.
    async fn replace(&self, new: Manifest) -> Result<Option<String>> {
        let id = new.id.clone();
        let old = self.manifest(&id)?;
        let Some(installed) = self.installed(&id) else {
            bail!("{} was removed meanwhile", new.name);
        };
        // Not while downloading: its account has the internet then.
        self.stop_container(&id).await?;
        if new.image != installed.image {
            let pulled = async {
                self.load_firewall(Some((&new, installed.slot))).await?;
                self.pull(&new).await
            }
            .await;
            if let Err(e) = pulled {
                tracing::warn!(id, "no update: {e:#}");
                self.drop_image(&new, &new.image).await;
                self.start(&id).await?;
                return Ok(Some(format!(
                    "Not updated, version {} still runs: {e:#}",
                    old.version
                )));
            }
        }
        self.save(|s| {
            if let Some(i) = s.installed.get_mut(&id) {
                i.image = new.image.clone();
                i.settings
                    .retain(|k, v| new.setting(k).is_some_and(|s| s.allows(v)));
            }
            s.from_file.insert(id.clone(), new.clone());
        })?;
        self.write_sites().await?;
        if new.image != installed.image {
            self.drop_image(&new, &installed.image).await;
        }
        self.start(&id).await.map(|()| None)
    }

    async fn drop_image(&self, m: &Manifest, image: &str) {
        let args = ["image", "rm", "--force", "--ignore", image];
        if let Err(e) = self.podman(m, &args).await {
            tracing::warn!(id = m.id, "an unused version is still on the card: {e:#}");
        }
    }

    /// Opens (or creates) the add-on's encrypted folder. `sidecar` owns the way in and the
    /// folders the owner fills; the add-on owns only `app`.
    async fn open_folder(&self, m: &Manifest, slot: u32, master: &MasterKey) -> Result<()> {
        let dir = render::data(&self.state_dir, &m.id);
        let user = render::user(&m.id);
        let key = folder_key(master, &m.id);
        open_encrypted(&dir, &key, &m.name).await?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750))?;
        system::chown(&dir, &format!("sidecar:{user}")).await?;
        let folders = dir.join("folders");
        let app_owner = render::data_owner(m, &self.place(m, slot));
        let mut make = vec![
            (dir.join("app"), 0o700, format!("{app_owner}:{app_owner}")),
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
        // A new version that runs as someone else.
        let app = dir.join("app");
        if std::fs::symlink_metadata(&app)?.uid() != app_owner {
            let app = app.to_str().context("odd path")?;
            let owner = format!("{app_owner}:{app_owner}");
            // Never through links: the add-on made what's in there.
            let args = ["-R", "-P", "--no-dereference", &owner, app];
            system::run("/usr/bin/chown", &args).await?;
        }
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
        if self.progress.lock().unwrap().get(id) == Some(&Progress::Installing) {
            return Ok(());
        }
        self.begin_download(&m)?;
        let me = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let _turn = me.turn.lock().await;
            let result = me.do_install(&id).await;
            me.finish(&id, result);
        });
        Ok(())
    }

    /// Checks what a download needs, then shows the add-on as installing.
    fn begin_download(&self, m: &Manifest) -> Result<()> {
        if self.key.lock().unwrap().is_none() {
            bail!("unlock the vault first");
        }
        // A system update still being checked may be rolled back, with /etc as it was before.
        if Path::new(UPDATE_TRIAL).exists() {
            bail!("Sidecar is finishing an update. Try again in a few minutes");
        }
        // The download plus the same again (or more) unpacked.
        let need = u64::from(m.download_mb) * 1_000_000 * 4 + SPARE_BYTES;
        if system::free_bytes(&self.state_dir).is_some_and(|free| free < need) {
            bail!(
                "{} needs {} MB free on the Sidecar",
                m.name,
                need / 1_000_000
            );
        }
        self.set_progress(&m.id, Some(Progress::Installing));
        Ok(())
    }

    async fn do_install(&self, id: &str) -> Result<()> {
        let m = &self.manifest(id)?;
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
            std::fs::remove_dir_all(render::home(&self.state_dir, id)).ok();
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

    /// Downloads the exact build the manifest names, and checks that it can run here. The
    /// size in a manifest is only a promise, so this also stops before the card is full.
    async fn pull(&self, m: &Manifest) -> Result<()> {
        let args = ["pull", "--quiet", &m.image];
        tokio::select! {
            done = self.podman(m, &args) => done.with_context(|| {
                format!(
                    "couldn't download {}. Check the Sidecar's internet connection",
                    m.name
                )
            })?,
            () = self.card_nearly_full() => {
                let unit = format!("{}.service", download_unit(&m.id));
                system::run("/usr/bin/systemctl", &["stop", &unit]).await.ok();
                bail!("{} is bigger than it said, and the card is almost full", m.name);
            }
        };
        let args = ["image", "inspect", "--format={{.Architecture}}", &m.image];
        let made_for = self.podman(m, &args).await?;
        let (made_for, here) = (made_for.trim(), system::container_arch());
        if made_for != here {
            bail!(
                "{} is made for {made_for} computers, and this Sidecar is {here}",
                m.name
            );
        }
        Ok(())
    }

    async fn card_nearly_full(&self) {
        while system::free_bytes(&self.state_dir).is_none_or(|free| free > SPARE_BYTES / 2) {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    /// Runs Podman as the add-on's account. In a unit of its own, so nothing of it is left
    /// running (or sees this process's files) when the add-on starts.
    /// Never while the add-on runs: when this unit ends, systemd removes the runtime folder they
    /// share, and with it the container's network.
    async fn podman(&self, m: &Manifest, podman_args: &[&str]) -> Result<String> {
        let user = render::user(&m.id);
        let runtime = render::runtime_dir(system::uid_of(&user).context("its account is missing")?);
        let home = render::home(&self.state_dir, &m.id);
        let home = home.to_str().context("odd path")?;
        let options = [
            format!("--unit={}", download_unit(&m.id)),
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
    }

    async fn remove(&self, id: &str, delete_data: bool) -> Result<()> {
        self.manifest(id)?;
        let _turn = self.turn.lock().await;
        let installed = self.installed(id);
        let kept = self.saved.lock().unwrap().kept.get(id).copied();
        let slot = match &installed {
            Some(i) => i.slot,
            None => match kept {
                Some(s) => s,
                None => {
                    // Its install failed: only the entry on the page is left.
                    self.set_progress(id, None);
                    return self.save(|s| {
                        s.from_file.remove(id);
                    });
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
            // Last: until here its manifest is needed to clear its site and rules.
            self.save(|s| {
                s.from_file.remove(id);
            })?;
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
        if keep_running == Some(true) && m.locks_with_vault {
            bail!("{} always locks with the vault", m.name);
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
        for m in &self.manifests() {
            let path = dir.join(format!("{}.caddy", m.id));
            let old = std::fs::read_to_string(&path).ok();
            let new = installed
                .get(&m.id)
                .map(|i| render::caddy_site(m, &self.place(m, i.slot)));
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
        for m in &self.manifests() {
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
                first_subuid: Some(self.place(m, slot).first_subuid()),
                network,
            });
        }
        // The sync engine: the internet and the home network, never this Sidecar's services.
        if let Some(uid) = system::uid_of(sync::USER) {
            rules.push(Rule {
                id: sync::ID.into(),
                uid,
                first_subuid: None,
                network: Network::Home,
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

    #[tokio::test]
    async fn some_addons_always_lock_with_the_vault() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Manager::load(tmp.path(), "x.example").unwrap();
        let open = Installed {
            keep_running: true,
            ..Default::default()
        };
        m.save(|s| {
            s.installed.insert("music".into(), open.clone());
            s.installed
                .insert("vaultwarden".into(), Installed::default());
        })
        .unwrap();
        let keep = |id| m.set_options(id, BTreeMap::new(), Some(true));
        keep("music").await.unwrap();
        let e = keep("vaultwarden").await.unwrap_err();
        assert!(e.to_string().contains("always locks"), "{e}");
        assert!(!m.installed("vaultwarden").unwrap().keep_running);
        // Chosen for a version that still allowed it.
        assert!(stays_open(&m.manifest("music").unwrap(), &open));
        assert!(!stays_open(&m.manifest("vaultwarden").unwrap(), &open));
    }

    fn own(id: &str, version: &str) -> String {
        sidecar_addons::CATALOG[0]
            .replacen("id = \"music\"", &format!("id = \"{id}\""), 1)
            .replacen(
                "version = \"0.65.0\"",
                &format!("version = \"{version}\""),
                1,
            )
    }

    #[test]
    fn a_file_cannot_pass_for_a_catalog_addon() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Manager::load(tmp.path(), "x.example").unwrap();
        let e = m.review(sidecar_addons::CATALOG[0]).unwrap_err();
        assert!(e.to_string().contains("Sidecar's own"), "{e}");
        assert!(m.install_file(sidecar_addons::CATALOG[0]).is_err());
        assert!(m.review("hello").is_err());
        // One that a newer Sidecar's catalog clashes with keeps working, and hides that one.
        let mine = Manifest::parse(&own("music", "9")).unwrap();
        m.save(|s| {
            s.from_file.insert("music".into(), mine);
        })
        .unwrap();
        let all = m.manifests();
        assert_eq!(all.len(), sidecar_addons::CATALOG.len());
        let music: Vec<_> = all.iter().filter(|m| m.id == "music").collect();
        assert_eq!((music.len(), music[0].version.as_str()), (1, "9"));
        assert!(m.review(&own("music", "10")).is_ok());
    }

    #[tokio::test]
    async fn files_are_reviewed_then_remembered() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Manager::load(tmp.path(), "x.example").unwrap();
        let r = m.review(&own("mine", "1")).unwrap();
        assert!(r.addon.from_file && r.before.is_none());
        // Nothing stays behind when it can't be installed (here: no vault key).
        assert!(m.install_file(&own("mine", "1")).is_err());
        assert!(!m.is_from_file("mine"));

        let first = Manifest::parse(&own("mine", "1")).unwrap();
        m.save(|s| {
            s.from_file.insert("mine".into(), first);
            s.kept.insert("mine".into(), 2);
        })
        .unwrap();
        let again = Manager::load(tmp.path(), "x.example").unwrap();
        assert_eq!(again.manifest("mine").unwrap().version, "1");
        // The page can say that a new file would get at the data kept from before.
        let r = again.review(&own("mine", "2")).unwrap();
        assert!(r.addon.has_kept_data);
        assert_eq!(r.before.unwrap().version, "1");
    }

    #[tokio::test]
    async fn an_install_that_failed_can_be_cleared() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Manager::load(tmp.path(), "x.example").unwrap();
        let mine = Manifest::parse(&own("mine", "1")).unwrap();
        m.save(|s| {
            s.from_file.insert("mine".into(), mine);
        })
        .unwrap();
        m.set_progress("mine", Some(Progress::Failed("no internet".into())));
        m.remove("mine", false).await.unwrap();
        assert!(m.manifest("mine").is_err());
    }
}
