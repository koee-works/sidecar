//! What the updater remembers, and the status the dashboard shows.
//!
//! - `status.json` survives restarts: the last check, the offered version, the last outcome.
//! - `/run/sidecar-update/activity.json` says what's happening now. It's gone after a restart.
//! - `trial.json` exists from just before the first file changes until the new version has
//!   proved itself or the old one is back. Finding it at boot is how a lost-power or failed
//!   update is noticed.

use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sidecar_proto::{UpdateOffer, UpdateOutcome, UpdatePhase, UpdateStatus};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::paths::Paths;

const STATUS: &str = "status.json";
const ACTIVITY: &str = "activity.json";
const TRIAL: &str = "trial.json";
/// Exists while the daily check is switched off.
const NO_AUTO_CHECK: &str = "no-auto-check";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub available: Option<UpdateOffer>,
    pub checked_at: Option<u64>,
    pub error: Option<String>,
    pub last: Option<UpdateOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Activity {
    phase: UpdatePhase,
    progress: Option<u8>,
    /// The updater's process, so a crashed one doesn't look busy forever.
    pid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Files are being replaced: some are old, some new.
    Installing,
    /// Everything is in place and the new version has to prove itself.
    Trial,
    /// The old files are being put back.
    Restoring,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trial {
    pub stage: Stage,
    pub from: String,
    pub to: String,
    /// Services that ran before and aren't on every Sidecar: they have to run afterwards too.
    pub must_run: Vec<String>,
    /// Restarts into the new version so far.
    pub boots: u32,
    /// Authelia's database was copied (at the first restart, before Authelia started).
    pub db_saved: bool,
    /// Why it's being undone.
    pub reason: Option<String>,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Replaces a file in one step and waits until it's on the card: power can go at any moment.
fn write<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let dir = path.parent().context("no parent folder")?;
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    f.write_all(&serde_json::to_vec_pretty(value)?)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

pub fn saved(p: &Paths) -> Saved {
    read(&p.state(STATUS)).unwrap_or_default()
}

pub fn update_saved(p: &Paths, change: impl FnOnce(&mut Saved)) -> Result<()> {
    let mut s = saved(p);
    change(&mut s);
    write(&p.state(STATUS), &s)
}

pub fn set_activity(p: &Paths, phase: UpdatePhase, progress: Option<u8>) {
    let a = Activity {
        phase,
        progress,
        pid: std::process::id(),
    };
    // Only for show: an update doesn't fail over it.
    if let Err(e) = write(&p.runtime(ACTIVITY), &a) {
        eprintln!("sidecar-update: {e:#}");
    }
}

pub fn clear_activity(p: &Paths) {
    let _ = remove(&p.runtime(ACTIVITY));
}

pub fn trial(p: &Paths) -> Option<Trial> {
    read(&p.state(TRIAL))
}

pub fn set_trial(p: &Paths, t: &Trial) -> Result<()> {
    write(&p.state(TRIAL), t)
}

pub fn end_trial(p: &Paths) -> Result<()> {
    remove(&p.state(TRIAL))
}

pub fn auto_check(p: &Paths) -> bool {
    !p.state(NO_AUTO_CHECK).exists()
}

pub fn set_auto_check(p: &Paths, on: bool) -> Result<()> {
    let f = p.state(NO_AUTO_CHECK);
    if on {
        remove(&f)
    } else {
        std::fs::create_dir_all(p.state(""))?;
        std::fs::write(&f, "").with_context(|| format!("writing {}", f.display()))
    }
}

/// Only the flashed image updates itself. A Sidecar installed from a checkout is updated by
/// running deploy/install.sh again.
pub fn supported(p: &Paths) -> bool {
    p.system("etc/sidecar/image").exists()
}

/// The whole picture, for the dashboard.
pub fn status(p: &Paths) -> UpdateStatus {
    let current = p.installed_version();
    let s = saved(p);
    let activity: Option<Activity> = read(&p.runtime(ACTIVITY))
        .filter(|a: &Activity| Path::new(&format!("/proc/{}", a.pid)).exists());
    let (phase, progress) = match (activity, trial(p)) {
        (Some(a), _) => (a.phase, a.progress),
        (None, Some(_)) => (UpdatePhase::Trial, None),
        (None, None) => (UpdatePhase::Idle, None),
    };
    UpdateStatus {
        supported: supported(p),
        phase,
        progress,
        // The offer outlives an update installed another way (from the card, say).
        available: s
            .available
            .filter(|o| crate::version::is_newer(&o.version, &current)),
        checked_at: s.checked_at,
        error: s.error,
        last: s.last,
        auto_check: auto_check(p),
        current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> (tempfile::TempDir, Paths) {
        let d = tempfile::tempdir().unwrap();
        let p = Paths::new(d.path());
        std::fs::create_dir_all(p.version_file().parent().unwrap()).unwrap();
        std::fs::write(p.version_file(), "v1.0.0\n").unwrap();
        (d, p)
    }

    #[test]
    fn a_fresh_sidecar_is_idle() {
        let (_d, p) = paths();
        let s = status(&p);
        assert_eq!(s.current, "v1.0.0");
        assert_eq!(s.phase, UpdatePhase::Idle);
        assert!(!s.supported && s.auto_check && s.available.is_none());
        set_auto_check(&p, false).unwrap();
        assert!(!status(&p).auto_check);
        set_auto_check(&p, true).unwrap();
        assert!(status(&p).auto_check);
    }

    #[test]
    fn an_offer_goes_away_once_installed() {
        let (_d, p) = paths();
        let offer = UpdateOffer {
            version: "v1.1.0".into(),
            size: 1,
            url: String::new(),
        };
        update_saved(&p, |s| s.available = Some(offer.clone())).unwrap();
        assert_eq!(status(&p).available, Some(offer));
        std::fs::write(p.version_file(), "v1.1.0\n").unwrap();
        assert_eq!(status(&p).available, None);
    }

    #[test]
    fn a_dead_updater_isnt_busy() {
        let (_d, p) = paths();
        set_activity(&p, UpdatePhase::Downloading, Some(40));
        assert_eq!(status(&p).phase, UpdatePhase::Downloading);
        assert_eq!(status(&p).progress, Some(40));
        let gone = Activity {
            phase: UpdatePhase::Downloading,
            progress: None,
            pid: u32::MAX,
        };
        write(&p.runtime(ACTIVITY), &gone).unwrap();
        assert_eq!(status(&p).phase, UpdatePhase::Idle);
    }
}
