//! Setting the clock from the host's browser.
//!
//! A Pi 4 has no clock battery. On a boot without internet (every first boot of a flashed
//! Sidecar, since no Wi-Fi is known yet) the clock starts at the last saved time, which can be
//! weeks old. Caddy then issues its HTTPS certificates "in the past": they look expired to the
//! browser, and trusting Sidecar's certificate doesn't make the warning go away.
//!
//! The computer on the USB link knows the time, so its browser sends it. The clock moves only
//! while it hasn't been set over the network (NTP), and only forward, so a host can't wind
//! Sidecar's clock back to make old certificates or sessions look valid again. After a move,
//! Caddy restarts so it issues certificates for the right dates.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use zbus::{proxy, zvariant::OwnedObjectPath, Connection};

/// Differences smaller than this are left alone: a browser's clock is rarely exact, and a
/// small step back and forth would only restart Caddy for nothing.
pub const MIN_STEP: Duration = Duration::from_secs(120);

#[proxy(
    interface = "org.freedesktop.timedate1",
    default_service = "org.freedesktop.timedate1",
    default_path = "/org/freedesktop/timedate1"
)]
trait Timedate {
    #[zbus(property, name = "NTP")]
    fn ntp(&self) -> zbus::Result<bool>;
    #[zbus(property, name = "NTPSynchronized")]
    fn ntp_synchronized(&self) -> zbus::Result<bool>;
    #[zbus(name = "SetNTP")]
    fn set_ntp(&self, use_ntp: bool, interactive: bool) -> zbus::Result<()>;
    fn set_time(&self, usec_utc: i64, relative: bool, interactive: bool) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait SystemdManager {
    fn try_restart_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
}

/// What to do with a time offered by the host.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// The clock came from the network: trust it over the host.
    KeepSynced,
    /// The host's time is not far enough ahead (or is behind): leave the clock alone.
    KeepClose,
    /// Move the clock forward to this many microseconds since the epoch.
    Set(i64),
}

pub fn decide(now: SystemTime, host_unix_ms: u64, ntp_synchronized: bool) -> Decision {
    if ntp_synchronized {
        return Decision::KeepSynced;
    }
    let host = UNIX_EPOCH + Duration::from_millis(host_unix_ms);
    match host.duration_since(now) {
        Ok(ahead) if ahead >= MIN_STEP => Decision::Set(
            i64::try_from(host_unix_ms)
                .unwrap_or(i64::MAX / 1000)
                .saturating_mul(1000),
        ),
        _ => Decision::KeepClose,
    }
}

/// Moves the clock to the host's time if [`decide`] says so. Returns whether it moved.
pub async fn set_from_host(host_unix_ms: u64) -> Result<bool> {
    let conn = Connection::system()
        .await
        .context("could not reach the system D-Bus")?;
    let td = TimedateProxy::new(&conn).await?;
    let synced = td.ntp_synchronized().await.unwrap_or(false);
    let usec = match decide(SystemTime::now(), host_unix_ms, synced) {
        Decision::Set(usec) => usec,
        Decision::KeepSynced | Decision::KeepClose => return Ok(false),
    };
    // timedated refuses SetTime while automatic sync is on, so pause it around the change.
    // timesyncd keeps trying the network afterwards, and a network time wins when it arrives.
    let ntp_was_on = td.ntp().await.unwrap_or(false);
    if ntp_was_on {
        td.set_ntp(false, false)
            .await
            .context("pausing automatic time sync")?;
    }
    let set = td.set_time(usec, false, false).await;
    if ntp_was_on {
        if let Err(e) = td.set_ntp(true, false).await {
            tracing::warn!("turning automatic time sync back on failed: {e}");
        }
    }
    set.context("setting the clock")?;
    tracing::info!("clock moved forward to the host's time");
    // New certificates for the right dates. try-restart: nothing happens if Caddy is stopped.
    SystemdManagerProxy::new(&conn)
        .await?
        .try_restart_unit("caddy.service", "replace")
        .await
        .context("restarting Caddy")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_MS: u64 = 1_780_000_000_000;

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(NOW_MS)
    }

    #[test]
    fn network_time_wins() {
        let later = NOW_MS + 30 * 86_400_000;
        assert_eq!(decide(now(), later, true), Decision::KeepSynced);
    }

    #[test]
    fn moves_forward_when_far_behind() {
        let later = NOW_MS + 30 * 86_400_000;
        assert_eq!(
            decide(now(), later, false),
            Decision::Set(later as i64 * 1000)
        );
    }

    #[test]
    fn never_moves_back() {
        assert_eq!(
            decide(now(), NOW_MS - 86_400_000, false),
            Decision::KeepClose
        );
    }

    #[test]
    fn ignores_small_differences() {
        assert_eq!(decide(now(), NOW_MS + 60_000, false), Decision::KeepClose);
        assert_eq!(
            decide(now(), NOW_MS + 120_000, false),
            Decision::Set((NOW_MS + 120_000) as i64 * 1000)
        );
    }
}
