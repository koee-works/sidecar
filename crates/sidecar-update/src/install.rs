//! Installing an update, and undoing it.
//!
//! Order matters, because the power can go at any moment (a Sidecar runs off the computer
//! it's plugged into):
//!
//! 1. Unpack and check everything, and install missing Debian packages. Nothing of Sidecar's
//!    has changed yet, so any problem just stops here.
//! 2. Copy every folder an update may change to `backup/`.
//! 3. Write `trial.json` (installing). From here on a restart puts the backup back.
//! 4. Copy the new files in, run the new version's `sidecar-configure`, mark `trial.json` as
//!    on trial, and restart.
//! 5. `verify` watches the new version start and then deletes the backup, or puts it back and
//!    restarts.
//!
//! Steps 3 to 5 are run by a copy of the updater (`guard`) outside the folders an update
//! changes, so a half-copied or broken new version can't take the way back with it.

use anyhow::{bail, ensure, Context, Result};
use sidecar_proto::{UpdateOutcome, UpdatePhase};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::health;
use crate::manifest::Manifest;
use crate::paths::{Paths, AUTHELIA_DB_DIR, MANAGED, PAYLOAD_DIRS};
use crate::run::{is_active, reboot, run, sync, systemctl};
use crate::state::{self, Stage, Trial};
use crate::version::is_newer;

/// Restarts into the new version before giving up on it. More than one, because pulling the
/// plug while it starts isn't the version's fault.
const MAX_BOOTS: u32 = 3;
/// How long the new version may take to come up, and how long it must then stay up.
const HEALTH_LIMIT: Duration = Duration::from_secs(6 * 60);
const STABLE_FOR: Duration = Duration::from_secs(30);
/// Left free on the card, on top of what the update needs.
const SPARE_BYTES: u64 = 64 * 1024 * 1024;

const DEPLOY: &str = "usr/local/share/sidecar/deploy";
const UNITS: &str = "etc/systemd/system";
/// What brings the old version back, so these must be there before anything changes.
const GUARD_UNITS: &[&str] = &[
    "sidecar-update-recover.service",
    "sidecar-update-verify.service",
];

/// The network is needed and isn't there (yet). Worth trying again later.
#[derive(Debug)]
pub struct NeedsNetwork;

impl std::fmt::Display for NeedsNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("this update needs an internet connection to install parts it's missing")
    }
}
impl std::error::Error for NeedsNetwork {}

/// Installs the update in `dir` (manifest already verified) and restarts into it.
pub fn install(p: &Paths, m: &Manifest, dir: &Path) -> Result<()> {
    ensure!(
        state::supported(p),
        "this Sidecar was installed from source; update it with deploy/install.sh"
    );
    ensure!(
        p.system("var/lib/sidecar-firstboot.done").exists(),
        "this Sidecar hasn't finished its first start"
    );
    ensure!(
        state::trial(p).is_none(),
        "the last update is still being checked; try again in a few minutes"
    );
    let from = p.installed_version();
    ensure!(
        is_newer(&m.version, &from),
        "{} isn't newer than what's installed ({from})",
        m.version
    );

    state::set_activity(p, UpdatePhase::Installing, None);
    for leftover in ["work", "backup"] {
        remove_dir(&p.state(leftover))?;
    }
    check_space(p, m)?;
    m.payload.check(&dir.join(&m.payload.name))?;
    let new = p.state("work");
    unpack(&dir.join(&m.payload.name), &new)?;
    ensure!(
        std::fs::read_to_string(new.join("usr/local/share/sidecar/VERSION"))
            .is_ok_and(|v| v.trim() == m.version),
        "the update's files are for another version"
    );
    install_packages(&m.packages)?;
    install_guard(p, &new)?;

    back_up(p)?;
    sync();
    let mut trial = Trial {
        stage: Stage::Installing,
        from: from.clone(),
        to: m.version.clone(),
        must_run: health::OPTIONAL
            .iter()
            .filter(|u| is_active(u))
            .map(|u| u.to_string())
            .collect(),
        boots: 0,
        db_saved: false,
        reason: None,
    };
    state::set_trial(p, &trial)?;
    println!("sidecar-update: installing {} over {from}", m.version);

    if let Err(e) = copy_in(p, &new).and_then(|()| configure(p)) {
        eprintln!("sidecar-update: putting {from} back: {e:#}");
        // The old version is still running; it only needs its files back.
        trial.stage = Stage::Restoring;
        state::set_trial(p, &trial)?;
        restore(p, false)?;
        systemctl(&["daemon-reload"])?;
        state::end_trial(p)?;
        clean_up(p);
        return Err(e.context("the new version couldn't be set up, so nothing was changed"));
    }

    trial.stage = Stage::Trial;
    sync();
    state::set_trial(p, &trial)?;
    remove_dir(&p.state("staged"))?;
    remove_dir(&new)?;
    state::set_activity(p, UpdatePhase::Restarting, None);
    println!("sidecar-update: restarting into {}", m.version);
    reboot()
}

fn check_space(p: &Paths, m: &Manifest) -> Result<()> {
    let mut du = Command::new("du");
    du.args(["-sbc", "--"]);
    du.args(MANAGED.iter().map(|r| p.system(r)).filter(|f| f.exists()));
    let backup = run(&mut du)?
        .lines()
        .last()
        .and_then(|l| l.split_whitespace().next()?.parse::<u64>().ok())
        .context("measuring what to back up")?;
    let free = run(Command::new("df")
        .args(["-B1", "--output=avail", "--"])
        .arg(p.state("")))?
    .lines()
    .last()
    .and_then(|l| l.trim().parse::<u64>().ok())
    .context("measuring free space")?;
    // Unpacked once in work/, and copied into place next to the files it replaces.
    let need = 2 * m.payload.unpacked + backup + SPARE_BYTES;
    if free < need {
        bail!(
            "there isn't enough room on the card: the update needs {} MB free and there are {} MB",
            need / 1_000_000,
            free / 1_000_000
        );
    }
    Ok(())
}

/// Unpacks a payload and makes sure it only holds files for the folders an update may change.
pub fn unpack(archive: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    run(Command::new("tar")
        .args(["-x", "--xz", "-p", "--numeric-owner", "-f"])
        .arg(archive)
        .arg("-C")
        .arg(to))
    .context("unpacking the update")?;
    check_layout(to, to)
}

fn check_layout(top: &Path, dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let rel = path.strip_prefix(top)?;
        if PAYLOAD_DIRS.iter().any(|d| rel.starts_with(d)) {
            continue;
        }
        let on_the_way = PAYLOAD_DIRS.iter().any(|d| Path::new(d).starts_with(rel));
        ensure!(
            on_the_way && path.symlink_metadata()?.is_dir(),
            "the update holds a file it shouldn't: {}",
            rel.display()
        );
        check_layout(top, &path)?;
    }
    Ok(())
}

fn install_packages(packages: &[String]) -> Result<()> {
    let missing: Vec<&String> = packages
        .iter()
        .filter(|p| {
            !run(Command::new("dpkg-query").args(["-W", "-f", "${db:Status-Status}", "--", p]))
                .is_ok_and(|s| s == "installed")
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    println!("sidecar-update: installing Debian packages: {missing:?}");
    let apt = || {
        let mut c = Command::new("apt-get");
        c.env("DEBIAN_FRONTEND", "noninteractive")
            .args(["-q", "-o", "DPkg::Lock::Timeout=300"]);
        c
    };
    // "update" succeeds without a network, so judge by whether the install works.
    let result = run(apt().arg("update")).and_then(|_| {
        run(apt()
            .args(["install", "-y", "--no-install-recommends", "--"])
            .args(&missing))
    });
    if let Err(e) = result {
        eprintln!("sidecar-update: {e:#}");
        return Err(NeedsNetwork.into());
    }
    Ok(())
}

/// Puts this updater, and the units that run it at boot, where an update can't break them.
fn install_guard(p: &Paths, new: &Path) -> Result<()> {
    let guard = p.state("guard");
    let me = std::env::current_exe()?;
    if me != guard {
        let tmp = p.state("guard.tmp");
        std::fs::copy(&me, &tmp).context("copying the updater")?;
        std::fs::rename(&tmp, &guard)?;
    }
    // Missing on a Sidecar that had no updater before this version.
    for unit in GUARD_UNITS {
        let to = p.system(UNITS).join(unit);
        if !to.exists() {
            std::fs::copy(new.join(DEPLOY).join("systemd").join(unit), &to)
                .with_context(|| format!("installing {unit}"))?;
        }
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&[&["enable"], GUARD_UNITS].concat())?;
    sync();
    Ok(())
}

fn remove_dir(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", dir.display()))
        }
        _ => Ok(()),
    }
}

/// `from/` onto `to/`, or one file onto another. rsync writes each file next to the old one
/// and then swaps them, and leaves files that are already right alone.
fn mirror(from: &Path, to: &Path, delete: bool) -> Result<()> {
    let mut c = Command::new("rsync");
    c.args(["-aH", "--checksum", "--numeric-ids"]);
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        if delete {
            // Afterwards, so nothing is missing for longer than it has to be.
            c.arg("--delete-after");
        }
        c.arg("--").arg(from.join("")).arg(to.join(""));
    } else {
        std::fs::create_dir_all(to.parent().context("no parent folder")?)?;
        c.arg("--").arg(from).arg(to);
    }
    run(&mut c).map(|_| ())
}

fn backup_of(p: &Paths, rel: &str) -> PathBuf {
    p.state("backup").join(rel)
}

fn back_up(p: &Paths) -> Result<()> {
    for rel in MANAGED {
        let from = p.system(rel);
        if from.exists() {
            mirror(&from, &backup_of(p, rel), true).context("copying the old version")?;
        }
    }
    Ok(())
}

fn copy_in(p: &Paths, new: &Path) -> Result<()> {
    for rel in PAYLOAD_DIRS {
        let from = new.join(rel);
        if from.exists() {
            mirror(&from, &p.system(rel), false).context("copying the new version")?;
        }
    }
    Ok(())
}

/// Puts everything back the way [`back_up`] found it. Safe to run again after being cut off.
fn restore(p: &Paths, with_db: bool) -> Result<()> {
    ensure!(
        p.state("backup/usr/local").is_dir(),
        "the copy of the old version is missing"
    );
    for rel in MANAGED {
        let kept = backup_of(p, rel);
        let to = p.system(rel);
        if kept.exists() {
            mirror(&kept, &to, true)?;
        } else if to.is_dir() {
            remove_dir(&to)?;
        } else {
            state::remove(&to)?;
        }
    }
    let db = backup_of(p, AUTHELIA_DB_DIR);
    if with_db && db.is_dir() {
        mirror(&db, &p.system(AUTHELIA_DB_DIR), true)?;
    }
    sync();
    Ok(())
}

/// The domain and USB address this Sidecar was set up with.
pub fn host_env(p: &Paths) -> (String, String) {
    let text = std::fs::read_to_string(p.system("etc/sidecar/host.env")).unwrap_or_default();
    let get = |key: &str, default: &str| {
        text.lines()
            .filter_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(str::trim)
            .find(|v| !v.is_empty())
            .unwrap_or(default)
            .to_owned()
    };
    (
        get("SIDECAR_DOMAIN", "10.12.194.1.sslip.io"),
        get("SIDECAR_PI_IP", "10.12.194.1"),
    )
}

/// Runs the new version's own setup, which writes the configuration and the units. It stops
/// with an error if, say, Caddy doesn't accept the new configuration.
fn configure(p: &Paths) -> Result<()> {
    let (domain, ip) = host_env(p);
    let deploy = p.system(DEPLOY);
    run(&mut Command::new("ldconfig"))?;
    run(&mut Command::new("systemd-sysusers"))?;
    run(Command::new(deploy.join("sidecar-configure"))
        .args(["--domain", &domain, "--pi-ip", &ip, "--share"])
        .arg(&deploy))?;
    Ok(())
}

fn clean_up(p: &Paths) {
    for dir in ["work", "backup"] {
        if let Err(e) = remove_dir(&p.state(dir)) {
            eprintln!("sidecar-update: {e:#}");
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Recovery {
    Nothing,
    /// The new version gets a (further) try.
    OnTrial,
    /// The old version is back; restart into it.
    PutBack,
}

/// Runs early at every start, before Sidecar's services.
pub fn recover(p: &Paths) -> Result<Recovery> {
    let Some(mut t) = state::trial(p) else {
        return Ok(Recovery::Nothing);
    };
    match t.stage {
        Stage::Trial if t.boots < MAX_BOOTS => {
            if !t.db_saved {
                let db = p.system(AUTHELIA_DB_DIR);
                if db.is_dir() {
                    mirror(&db, &backup_of(p, AUTHELIA_DB_DIR), true)?;
                    sync();
                }
                t.db_saved = true;
            }
            t.boots += 1;
            state::set_trial(p, &t)?;
            println!("sidecar-update: {} is on trial, start {}", t.to, t.boots);
            Ok(Recovery::OnTrial)
        }
        Stage::Trial => {
            put_back(p, t, "it didn't finish starting")?;
            Ok(Recovery::PutBack)
        }
        Stage::Installing | Stage::Restoring => {
            put_back(p, t, "the power went while it was being installed")?;
            Ok(Recovery::PutBack)
        }
    }
}

fn put_back(p: &Paths, mut t: Trial, reason: &str) -> Result<()> {
    let reason = t.reason.take().unwrap_or_else(|| reason.to_owned());
    println!("sidecar-update: putting {} back: {reason}", t.from);
    t.stage = Stage::Restoring;
    t.reason = Some(reason.clone());
    state::set_trial(p, &t)?;
    restore(p, t.db_saved)?;
    state::update_saved(p, |s| {
        s.last = Some(UpdateOutcome {
            from: t.from.clone(),
            to: t.to.clone(),
            ok: false,
            reason: Some(reason),
            at: state::now(),
        })
    })?;
    state::end_trial(p)?;
    clean_up(p);
    Ok(())
}

fn keep(p: &Paths, t: &Trial) -> Result<()> {
    state::update_saved(p, |s| {
        s.available = None;
        s.error = None;
        s.last = Some(UpdateOutcome {
            from: t.from.clone(),
            to: t.to.clone(),
            ok: true,
            reason: None,
            at: state::now(),
        })
    })?;
    state::end_trial(p)?;
    sync();
    clean_up(p);
    let _ = remove_dir(&p.state("available"));
    sync();
    println!("sidecar-update: {} works; keeping it", t.to);
    Ok(())
}

/// Runs at every start: watches a version on trial, then keeps it or goes back.
pub fn verify(p: &Paths) -> Result<()> {
    let Some(mut t) = state::trial(p) else {
        return Ok(());
    };
    ensure!(
        t.stage == Stage::Trial,
        "nothing to check: the old version is being put back"
    );
    let start = Instant::now();
    // Healthy since when, and with how many restarts behind it.
    let mut healthy: Option<(Instant, u32)> = None;
    let mut reason = String::new();
    while start.elapsed() < HEALTH_LIMIT {
        match health::check(p, &t) {
            Ok(restarts) => match healthy {
                Some((since, r)) if r == restarts => {
                    if since.elapsed() >= STABLE_FOR {
                        return keep(p, &t);
                    }
                }
                _ => healthy = Some((Instant::now(), restarts)),
            },
            Err(e) => {
                if e != reason {
                    println!("sidecar-update: not yet: {e}");
                }
                reason = e;
                healthy = None;
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    if reason.is_empty() {
        reason = "its services kept restarting".into();
    }
    report(p, &t, &reason);
    t.reason = Some(reason.clone());
    let _ = systemctl(&[
        "stop",
        "caddy.service",
        "sidecar-web.service",
        "authelia.service",
        "sidecar-addons.service",
        "sidecar-helper.service",
        "guacd.service",
    ]);
    put_back(p, t, &reason)?;
    reboot()
}

/// Leaves the failed version's log on the boot partition, where any computer can read it.
fn report(p: &Paths, t: &Trial, reason: &str) {
    let log = run(Command::new("journalctl").args([
        "-b",
        "--no-pager",
        "-n",
        "400",
        "-u",
        "sidecar-*",
        "-u",
        "caddy",
        "-u",
        "authelia",
        "-u",
        "guacd",
    ]))
    .unwrap_or_else(|e| format!("{e:#}"));
    let text = format!(
        "Sidecar {} was installed but didn't work: {reason}.\n\
         Sidecar went back to {}. Your account, notes and files weren't touched.\n\
         You can delete this file.\n\n{log}",
        t.to, t.from
    );
    let file = p.system("boot/firmware/sidecar-update-problem.txt");
    if let Err(e) = std::fs::write(&file, text.replace('\n', "\r\n")) {
        eprintln!("sidecar-update: writing {}: {e}", file.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(p: &Paths, rel: &str, text: &str) {
        let f = p.system(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }
    fn get(p: &Paths, rel: &str) -> Option<String> {
        std::fs::read_to_string(p.system(rel)).ok()
    }

    /// A Sidecar on v1, the way it looks just before files change.
    fn sidecar() -> (tempfile::TempDir, Paths, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = Paths::new(d.path().join("sys"));
        put(&p, "usr/local/share/sidecar/VERSION", "v1.0.0\n");
        put(&p, "usr/local/bin/sidecar-web", "old web");
        put(&p, "etc/systemd/system/sidecar-web.service", "old unit");
        put(&p, "etc/caddy/Caddyfile", "old caddy");
        put(
            &p,
            "etc/sidecar/host.env",
            "SIDECAR_DOMAIN=my.example\nSIDECAR_PI_IP=10.0.0.1\n",
        );
        put(&p, "var/lib/sidecar/vault/note", "secret");
        put(&p, "var/lib/authelia/db.sqlite3", "old db");
        let new = d.path().join("new");
        let n = Paths::new(&new);
        put(&n, "usr/local/share/sidecar/VERSION", "v1.1.0\n");
        put(&n, "usr/local/bin/sidecar-web", "new web");
        put(&n, "usr/local/bin/sidecar-new", "added");
        put(&n, "etc/systemd/system/new.service", "added unit");
        (d, p, new)
    }

    fn trial(stage: Stage) -> Trial {
        Trial {
            stage,
            from: "v1.0.0".into(),
            to: "v1.1.0".into(),
            must_run: vec![],
            boots: 0,
            db_saved: false,
            reason: None,
        }
    }

    fn assert_old(p: &Paths) {
        assert_eq!(p.installed_version(), "v1.0.0");
        assert_eq!(get(p, "usr/local/bin/sidecar-web").unwrap(), "old web");
        assert_eq!(get(p, "etc/caddy/Caddyfile").unwrap(), "old caddy");
        assert_eq!(get(p, "usr/local/bin/sidecar-new"), None);
        assert_eq!(get(p, "etc/systemd/system/new.service"), None);
        assert_eq!(get(p, "etc/NetworkManager/conf.d/x.conf"), None);
        assert_eq!(get(p, "var/lib/sidecar/vault/note").unwrap(), "secret");
        assert!(!p.state("backup").exists());
        let last = state::saved(p).last.unwrap();
        assert!(!last.ok && last.from == "v1.0.0" && last.to == "v1.1.0");
        assert_eq!(state::trial(p), None);
    }

    #[test]
    fn power_lost_while_copying_puts_the_old_version_back() {
        let (_d, p, new) = sidecar();
        back_up(&p).unwrap();
        state::set_trial(&p, &trial(Stage::Installing)).unwrap();
        copy_in(&p, &new).unwrap();
        put(&p, "etc/caddy/Caddyfile", "half a cad");
        put(&p, "etc/NetworkManager/conf.d/x.conf", "new folder");
        assert_eq!(p.installed_version(), "v1.1.0");
        assert_eq!(recover(&p).unwrap(), Recovery::PutBack);
        assert_old(&p);
        assert_eq!(recover(&p).unwrap(), Recovery::Nothing);
    }

    #[test]
    fn power_lost_while_putting_back_starts_over() {
        let (_d, p, new) = sidecar();
        back_up(&p).unwrap();
        copy_in(&p, &new).unwrap();
        // Half done: some files are old again, one is gone.
        put(&p, "usr/local/bin/sidecar-web", "old web");
        std::fs::remove_file(p.version_file()).unwrap();
        let mut t = trial(Stage::Restoring);
        t.reason = Some("the dashboard didn't answer".into());
        state::set_trial(&p, &t).unwrap();
        assert_eq!(recover(&p).unwrap(), Recovery::PutBack);
        assert_old(&p);
        assert_eq!(
            state::saved(&p).last.unwrap().reason.unwrap(),
            "the dashboard didn't answer"
        );
    }

    #[test]
    fn a_version_that_never_gets_ready_is_undone_after_three_starts() {
        let (_d, p, new) = sidecar();
        back_up(&p).unwrap();
        copy_in(&p, &new).unwrap();
        state::set_trial(&p, &trial(Stage::Trial)).unwrap();
        for _ in 0..MAX_BOOTS {
            assert_eq!(recover(&p).unwrap(), Recovery::OnTrial);
            put(&p, "var/lib/authelia/db.sqlite3", "upgraded db");
        }
        assert_eq!(recover(&p).unwrap(), Recovery::PutBack);
        assert_old(&p);
        // The database from before the first start of the new version.
        assert_eq!(get(&p, "var/lib/authelia/db.sqlite3").unwrap(), "old db");
    }

    #[test]
    fn a_working_version_is_kept() {
        let (_d, p, new) = sidecar();
        back_up(&p).unwrap();
        copy_in(&p, &new).unwrap();
        state::set_trial(&p, &trial(Stage::Trial)).unwrap();
        keep(&p, &state::trial(&p).unwrap()).unwrap();
        assert_eq!(p.installed_version(), "v1.1.0");
        assert_eq!(get(&p, "var/lib/sidecar/vault/note").unwrap(), "secret");
        assert!(state::saved(&p).last.unwrap().ok);
        assert!(!p.state("backup").exists());
        assert_eq!(recover(&p).unwrap(), Recovery::Nothing);
    }

    #[test]
    fn never_restores_from_a_missing_backup() {
        let (_d, p, _new) = sidecar();
        state::set_trial(&p, &trial(Stage::Installing)).unwrap();
        assert!(recover(&p).is_err());
        assert_eq!(get(&p, "usr/local/bin/sidecar-web").unwrap(), "old web");
    }

    #[test]
    fn unpacks_only_into_allowed_folders() {
        let (d, _p, new) = sidecar();
        let pack = |name: &str| {
            let tar = d.path().join(name);
            run(Command::new("tar")
                .arg("-cJf")
                .arg(&tar)
                .arg("-C")
                .arg(&new)
                .arg("."))
            .unwrap();
            tar
        };
        unpack(&pack("good.tar.xz"), &d.path().join("a")).unwrap();
        std::fs::create_dir_all(new.join("etc/caddy")).unwrap();
        assert!(unpack(&pack("dir.tar.xz"), &d.path().join("b")).is_err());
        std::fs::remove_dir(new.join("etc/caddy")).unwrap();
        std::fs::write(new.join("etc/passwd"), "").unwrap();
        assert!(unpack(&pack("file.tar.xz"), &d.path().join("c")).is_err());
    }

    #[test]
    fn reads_the_address_settings() {
        let (_d, p, _new) = sidecar();
        assert_eq!(host_env(&p), ("my.example".into(), "10.0.0.1".into()));
        std::fs::remove_file(p.system("etc/sidecar/host.env")).unwrap();
        assert_eq!(host_env(&p).1, "10.12.194.1");
    }
}
