//! Shut down, restart, sleep and wake.
//!
//! Power off and restart go through systemd, a couple of seconds after the helper has
//! answered, so the browser hears back before the link drops. Sleep is the
//! `sidecar-sleep.service` unit: starting it runs `sidecar-power sleep`, stopping it runs
//! `sidecar-power wake`. Keeping the state in a unit means systemd remembers it, and a
//! restart always comes back awake.

use std::time::Duration;

use anyhow::{Context, Result};
use zbus::{proxy, zvariant::OwnedObjectPath, Connection};

pub const SLEEP_UNIT: &str = "sidecar-sleep.service";

/// How long power off and restart wait after answering.
const GRACE: Duration = Duration::from_secs(2);

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait Manager {
    fn start_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    fn load_unit(&self, name: &str) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.systemd1.Unit",
    default_service = "org.freedesktop.systemd1"
)]
trait Unit {
    #[zbus(property)]
    fn active_state(&self) -> zbus::Result<String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Off {
    PowerOff,
    Reboot,
}

impl Off {
    fn target(self) -> &'static str {
        match self {
            Off::PowerOff => "poweroff.target",
            Off::Reboot => "reboot.target",
        }
    }
}

async fn manager() -> Result<(Connection, ManagerProxy<'static>)> {
    let conn = Connection::system()
        .await
        .context("could not reach the system D-Bus")?;
    let m = ManagerProxy::new(&conn).await?;
    Ok((conn, m))
}

/// Checks systemd can be reached now, then powers off or restarts after [`GRACE`].
pub async fn schedule(off: Off) -> Result<()> {
    let (_conn, m) = manager().await?;
    // Fail now (and tell the browser) if the unit can't even be found.
    m.load_unit(off.target()).await.context("asking systemd")?;
    tokio::spawn(async move {
        tokio::time::sleep(GRACE).await;
        tracing::info!(target = off.target(), "powering down");
        if let Err(e) = m.start_unit(off.target(), "replace-irreversibly").await {
            tracing::error!("could not start {}: {e}", off.target());
        }
    });
    Ok(())
}

/// Starts a unit without waiting for it to finish.
pub async fn start(name: &str) -> Result<()> {
    let (_conn, m) = manager().await?;
    m.start_unit(name, "replace")
        .await
        .with_context(|| format!("starting {name}"))?;
    Ok(())
}

/// Starts a oneshot unit and waits until it has finished.
pub async fn run_oneshot(name: &str, limit: Duration) -> Result<()> {
    let (conn, m) = manager().await?;
    let path = m.load_unit(name).await.context("asking systemd")?;
    m.start_unit(name, "replace").await.context("starting it")?;
    let unit = UnitProxy::builder(&conn)
        .path(path)?
        // Always ask: the state changes within milliseconds.
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        match unit.active_state().await?.as_str() {
            "inactive" | "active" => return Ok(()),
            "failed" => anyhow::bail!("it failed; see its log"),
            _ if tokio::time::Instant::now() >= deadline => anyhow::bail!("it took too long"),
            _ => {}
        }
    }
}

/// Starts a unit that stays active once its work is done, and waits for that.
pub async fn start_and_wait(name: &str, limit: Duration) -> Result<()> {
    let (conn, m) = manager().await?;
    let path = m.load_unit(name).await.context("asking systemd")?;
    m.start_unit(name, "replace")
        .await
        .context("asking systemd")?;
    let unit = UnitProxy::builder(&conn)
        .path(path)?
        // Always ask: the state changes within milliseconds.
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let deadline = tokio::time::Instant::now() + limit;
    // "inactive" is both "not begun yet" and "stopped right after", so give it a moment.
    let mut idle = 0;
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        match unit.active_state().await?.as_str() {
            "active" => return Ok(()),
            "failed" => anyhow::bail!("{name} failed; see its log"),
            "inactive" if idle >= 20 => anyhow::bail!("{name} stopped right away"),
            "inactive" => idle += 1,
            _ if tokio::time::Instant::now() >= deadline => anyhow::bail!("{name} took too long"),
            _ => {}
        }
    }
}

/// Stops a unit and waits until its stop command has finished.
pub async fn stop_and_wait(name: &str, limit: Duration) -> Result<()> {
    let (conn, m) = manager().await?;
    let path = m.load_unit(name).await.context("asking systemd")?;
    m.stop_unit(name, "replace")
        .await
        .context("asking systemd")?;
    let unit = UnitProxy::builder(&conn)
        .path(path)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        match unit.active_state().await?.as_str() {
            "inactive" => return Ok(()),
            "failed" => anyhow::bail!("{name} failed; see its log"),
            _ if tokio::time::Instant::now() >= deadline => anyhow::bail!("{name} took too long"),
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

pub async fn sleeping() -> Result<bool> {
    let (conn, m) = manager().await?;
    let path = m.load_unit(SLEEP_UNIT).await.context("asking systemd")?;
    let unit = UnitProxy::builder(&conn).path(path)?.build().await?;
    let state = unit.active_state().await?;
    Ok(matches!(state.as_str(), "active" | "activating"))
}

pub async fn set_sleeping(sleep: bool) -> Result<()> {
    let (_conn, m) = manager().await?;
    if sleep {
        m.start_unit(SLEEP_UNIT, "replace")
            .await
            .context("starting sleep mode")?;
    } else {
        m.stop_unit(SLEEP_UNIT, "replace")
            .await
            .context("leaving sleep mode")?;
    }
    Ok(())
}
