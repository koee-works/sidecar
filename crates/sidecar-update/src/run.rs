//! Running the system's own programs.

use anyhow::{bail, Context, Result};
use std::process::{Command, Stdio};

/// Runs a program and returns what it printed. On failure the error holds the end of its
/// error output, which also ends up in the journal.
pub fn run(cmd: &mut Command) -> Result<String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("starting {name}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = err.trim().lines().collect();
        let tail = lines[lines.len().saturating_sub(5)..].join("\n");
        bail!("{name} failed ({}): {tail}", out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn systemctl(args: &[&str]) -> Result<String> {
    run(Command::new("systemctl").args(args))
}

pub fn is_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .status()
        .is_ok_and(|s| s.success())
}

/// Everything written so far is on the card, not only in memory.
pub fn sync() {
    if let Err(e) = run(&mut Command::new("sync")) {
        eprintln!("sidecar-update: {e:#}");
    }
}

pub fn reboot() -> Result<()> {
    sync();
    systemctl(&["--no-block", "reboot"]).map(|_| ())
}
