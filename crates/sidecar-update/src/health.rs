//! Does the new version work? Asked after the restart, from outside the version itself.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::time::Duration;

use crate::paths::Paths;
use crate::run::{is_active, systemctl};
use crate::state::Trial;

const CORE: &[&str] = &[
    "sidecar-helper.service",
    "sidecar-web.service",
    "sidecar-addons.service",
    "caddy.service",
];

/// Services not every Sidecar runs. One that ran before the update has to run after it. The
/// USB gadget matters most: without it nobody can reach the dashboard.
pub const OPTIONAL: &[&str] = &[
    "sidecar-gadget.service",
    "guacd.service",
    "tailscaled.service",
];

/// What's wrong, in words for the owner, or how often the services have restarted so far
/// (a number that has to stay the same for the version to count as stable).
pub fn check(p: &Paths, trial: &Trial) -> Result<u32, String> {
    if p.installed_version() != trial.to {
        return Err("its files weren't all in place".into());
    }
    let has_account =
        std::fs::metadata(p.system("etc/authelia/users.yml")).is_ok_and(|m| m.len() > 0);
    let mut units: Vec<&str> = CORE.to_vec();
    if has_account {
        units.push("authelia.service");
    }
    units.extend(trial.must_run.iter().map(String::as_str));
    if let Some(u) = units.iter().find(|u| !is_active(u)) {
        return Err(format!("{u} didn't start"));
    }

    helper_answers().map_err(|e| {
        eprintln!("sidecar-update: helper: {e}");
        "the system helper didn't answer".to_owned()
    })?;
    if http("http://127.0.0.1:8080/healthz", None) != Some(200) {
        return Err("the dashboard didn't answer".into());
    }
    // Through the front door: Caddy, then sign-in (a redirect), or setup on a new Sidecar.
    let host = format!("sidecar.{}", crate::install::host_env(p).0);
    if http(&format!("https://{host}/"), Some(&host)) != Some(302) {
        return Err("the sign-in page didn't answer".into());
    }
    if has_account {
        let auth = format!("auth.{}", crate::install::host_env(p).0);
        if http(&format!("https://{auth}/"), Some(&auth)) != Some(200) {
            return Err("the sign-in page didn't answer".into());
        }
    }
    Ok(units.iter().map(|u| restarts(u)).sum())
}

fn restarts(unit: &str) -> u32 {
    systemctl(&["show", "-p", "NRestarts", "--value", unit])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// The status code of a page on this Sidecar.
fn http(url: &str, host: Option<&str>) -> Option<u16> {
    let mut c = Command::new("curl");
    // -k: Sidecar's certificates come from its own authority, which it doesn't trust itself.
    c.args(["-sk", "-m", "10", "-o", "/dev/null", "-w", "%{http_code}"]);
    if let Some(h) = host {
        c.args(["--resolve", &format!("{h}:443:127.0.0.1")]);
    }
    let out = c.arg("--").arg(url).output().ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn helper_answers() -> anyhow::Result<()> {
    let mut s = UnixStream::connect(sidecar_proto::DEFAULT_SOCKET_PATH)?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut line = serde_json::to_vec(&sidecar_proto::Request::SetupStatus)?;
    line.push(b'\n');
    s.write_all(&line)?;
    let mut answer = String::new();
    BufReader::new(s).read_line(&mut answer)?;
    anyhow::ensure!(
        answer.contains("\"setup_status\""),
        "unexpected answer: {}",
        answer.trim()
    );
    Ok(())
}
