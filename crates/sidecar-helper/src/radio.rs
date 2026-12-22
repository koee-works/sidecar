//! The Wi-Fi country and the radios' blocks.
//!
//! Raspberry Pi OS blocks every radio until told otherwise. Unblocking them, and setting the
//! Wi-Fi country, takes `rfkill` and `iw`; the helper runs no programs, so it writes the
//! country to a file and starts `sidecar-radio.service` (deploy/boot/sidecar-radio), which
//! also runs at every boot.

use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use sidecar_proto::WifiRadio;

/// Read by deploy/boot/sidecar-radio.
const COUNTRY_FILE: &str = "wifi-country";
const UNIT: &str = "sidecar-radio.service";

pub const NEEDS_COUNTRY: &str =
    "Wi-Fi is off until you pick the country you're in. Do that on the Network page";

pub fn country(state_dir: &Path) -> Option<String> {
    let c = std::fs::read_to_string(state_dir.join(COUNTRY_FILE)).ok()?;
    let c = c.trim();
    sidecar_proto::is_wifi_country(c).then(|| c.to_owned())
}

pub async fn status(state_dir: &Path) -> Result<WifiRadio> {
    Ok(WifiRadio {
        enabled: crate::nm::wifi_enabled().await?,
        country: country(state_dir),
    })
}

pub async fn set_country(state_dir: &Path, country: &str) -> Result<WifiRadio> {
    crate::netctl::write_private(&state_dir.join(COUNTRY_FILE), &format!("{country}\n"))
        .context("saving the Wi-Fi country")?;
    unblock().await?;
    status(state_dir).await
}

/// Runs `sidecar-radio` and waits for it.
pub async fn unblock() -> Result<()> {
    if let Err(e) = crate::power::run_oneshot(UNIT, Duration::from_secs(20)).await {
        tracing::warn!("{UNIT}: {e:#}");
        return Err(anyhow!(
            "The Sidecar couldn't switch its radios on. Restart it and try again"
        ));
    }
    Ok(())
}

/// Turns Wi-Fi on if it's off (asleep, say). Refuses while no country is chosen.
pub async fn ensure_wifi(state_dir: &Path) -> Result<()> {
    let s = status(state_dir).await?;
    if s.needs_country() {
        return Err(anyhow!(NEEDS_COUNTRY));
    }
    if !s.enabled {
        unblock().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_known_countries() {
        let dir = std::env::temp_dir().join(format!("sidecar-radio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(country(&dir), None);
        std::fs::write(dir.join(COUNTRY_FILE), "US\n").unwrap();
        assert_eq!(country(&dir).as_deref(), Some("US"));
        std::fs::write(dir.join(COUNTRY_FILE), "zz").unwrap();
        assert_eq!(country(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
