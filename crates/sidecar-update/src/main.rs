//! `sidecar-update`: checks for, installs, and if need be undoes Sidecar updates. Run by the
//! `sidecar-update-*` systemd units; see docs/updates.md.

use anyhow::{bail, Context, Result};
use sidecar_proto::UpdatePhase;
use std::fs::File;
use std::process::ExitCode;

use sidecar_update::install::{NeedsNetwork, Recovery};
use sidecar_update::manifest::{self, Key};
use sidecar_update::paths::Paths;
use sidecar_update::{fetch, install, run, state};

const USAGE: &str = "usage: sidecar-update COMMAND\n\n\
    check [--auto]      look for a newer version (--auto: only if the daily check is on)\n\
    install             download the version the last check found, install it and restart\n\
    install --staged    install the update in /var/lib/sidecar-update/staged and restart\n\
    status              print what the dashboard shows\n\n\
    recover, verify     run at boot, for an update that was just installed";

/// `install --staged` without the internet it needs; its unit tries again.
const EXIT_TRY_AGAIN: u8 = 75;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let p = Paths::new("/");
    let result = match args[..] {
        ["check"] => exclusively(&p, || check(&p)),
        ["check", "--auto"] => auto_check(&p),
        ["install"] => install_offered(&p),
        ["install", "--staged"] => install_staged(&p),
        ["recover"] => match install::recover(&p) {
            Ok(Recovery::PutBack) => run::reboot(),
            other => other.map(|_| ()),
        },
        ["verify"] => install::verify(&p),
        ["status"] => serde_json::to_string_pretty(&state::status(&p))
            .map(|s| println!("{s}"))
            .map_err(Into::into),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sidecar-update: {e:#}");
            if e.is::<NeedsNetwork>() {
                ExitCode::from(EXIT_TRY_AGAIN)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

fn key() -> Result<Key> {
    // Set by root in tests, to check updates that CI signs with a throwaway key.
    match std::env::var("SIDECAR_UPDATE_KEY_FILE") {
        Ok(f) if !f.is_empty() => {
            Key::from_pem(&std::fs::read_to_string(&f).with_context(|| format!("reading {f}"))?)
        }
        _ => Key::from_pem(manifest::RELEASE_KEY),
    }
}

/// Runs `work` as the only check or install, and shows how it went on the dashboard.
fn exclusively(p: &Paths, work: impl FnOnce() -> Result<()>) -> Result<()> {
    std::fs::create_dir_all(p.runtime(""))?;
    let lock = File::create(p.runtime("lock"))?;
    if lock.try_lock().is_err() {
        bail!("another check or update is running");
    }
    state::update_saved(p, |s| s.error = None)?;
    let result = work();
    if let Err(e) = &result {
        // The outermost message is written for the owner; the journal gets all of it.
        state::update_saved(p, |s| s.error = Some(e.to_string()))?;
    }
    // After a successful install the restart is on its way: keep saying so.
    if result.is_err() || !state::trial(p).is_some_and(|t| t.boots == 0) {
        state::clear_activity(p);
    }
    result
}

fn check(p: &Paths) -> Result<()> {
    state::set_activity(p, UpdatePhase::Checking, None);
    let offer = fetch::check(p, &fetch::Source::default(), &key()?)?;
    match &offer {
        Some(o) => println!("sidecar-update: {} is available", o.version),
        None => println!("sidecar-update: up to date"),
    }
    state::update_saved(p, |s| {
        s.available = offer;
        s.checked_at = Some(state::now());
    })
}

/// The daily check. A Sidecar is often offline, so not getting through isn't worth telling
/// the owner about: "last checked" says enough.
fn auto_check(p: &Paths) -> Result<()> {
    if !state::auto_check(p) || !state::supported(p) || state::trial(p).is_some() {
        return Ok(());
    }
    exclusively(p, || {
        if let Err(e) = check(p) {
            println!("sidecar-update: daily check: {e:#}");
        }
        Ok(())
    })
}

fn install_offered(p: &Paths) -> Result<()> {
    exclusively(p, || {
        let dir = p.state("available");
        state::set_activity(p, UpdatePhase::Downloading, None);
        let m = fetch::read_verified(&dir, &key()?)
            .context("there's no update to install; check for updates first")?;
        fetch::payload(p, &fetch::Source::default(), &m, &dir)?;
        install::install(p, &m, &dir)
    })
}

/// An update put on the card from another computer (deploy/update/update-card.sh).
fn install_staged(p: &Paths) -> Result<()> {
    let dir = p.state("staged");
    let result = exclusively(p, || {
        // Let the system finish starting, so it's known which services run on this Sidecar.
        let _ = run::systemctl(&["is-system-running", "--wait"]);
        let m = fetch::read_verified(&dir, &key()?)?;
        install::install(p, &m, &dir)
    });
    if result.as_ref().is_err_and(|e| !e.is::<NeedsNetwork>()) {
        // It won't get better by itself, and mustn't be tried again at every start.
        let _ = std::fs::remove_dir_all(&dir);
    }
    result
}
