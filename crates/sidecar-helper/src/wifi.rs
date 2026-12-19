//! Wi-Fi listing through NetworkManager's D-Bus API.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result};
use sidecar_proto::{WifiNetwork, WifiSecurity};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};
use zbus::{proxy, Connection};

pub(crate) const NM_DEVICE_TYPE_WIFI: u32 = 2;

// NM80211ApFlags / NM80211ApSecurityFlags, from NetworkManager's nm-dbus-interface.h.
const AP_FLAGS_PRIVACY: u32 = 0x1;
const SEC_KEY_MGMT_PSK: u32 = 0x100;
const SEC_KEY_MGMT_802_1X: u32 = 0x200;
const SEC_KEY_MGMT_SAE: u32 = 0x400;
const SEC_KEY_MGMT_OWE: u32 = 0x800;
const SEC_KEY_MGMT_OWE_TM: u32 = 0x1000;
const SEC_KEY_MGMT_EAP_SUITE_B_192: u32 = 0x2000;

#[proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager"
)]
pub(crate) trait NetworkManager {
    fn get_devices(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
    #[allow(clippy::type_complexity)]
    fn add_and_activate_connection(
        &self,
        connection: HashMap<&str, HashMap<&str, Value<'_>>>,
        device: &ObjectPath<'_>,
        specific_object: &ObjectPath<'_>,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;
    #[zbus(property)]
    fn primary_connection(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(property)]
    fn connectivity(&self) -> zbus::Result<u32>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Device",
    default_service = "org.freedesktop.NetworkManager"
)]
pub(crate) trait Device {
    #[zbus(property)]
    fn device_type(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn interface(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn active_connection(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(property)]
    fn ip4_config(&self) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Device.Wireless",
    default_service = "org.freedesktop.NetworkManager"
)]
pub(crate) trait Wireless {
    fn get_all_access_points(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
    fn request_scan(&self, options: HashMap<&str, Value<'_>>) -> zbus::Result<()>;
    #[zbus(property)]
    fn active_access_point(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(property)]
    fn last_scan(&self) -> zbus::Result<i64>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.AccessPoint",
    default_service = "org.freedesktop.NetworkManager"
)]
pub(crate) trait AccessPoint {
    #[zbus(property)]
    fn ssid(&self) -> zbus::Result<Vec<u8>>;
    #[zbus(property)]
    fn strength(&self) -> zbus::Result<u8>;
    #[zbus(property)]
    fn frequency(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn flags(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn wpa_flags(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn rsn_flags(&self) -> zbus::Result<u32>;
}

/// Lists the Wi-Fi networks every Wi-Fi device can see, strongest first, one entry per SSID.
pub async fn list_networks(rescan: bool) -> Result<Vec<WifiNetwork>> {
    let conn = Connection::system()
        .await
        .context("could not reach the system D-Bus")?;
    let nm = NetworkManagerProxy::new(&conn)
        .await
        .context("NetworkManager is not available")?;

    let mut found = Vec::new();
    for path in nm.get_devices().await? {
        let device = DeviceProxy::builder(&conn)
            .path(path.clone())?
            .build()
            .await?;
        if device.device_type().await? != NM_DEVICE_TYPE_WIFI {
            continue;
        }
        let iface = device.interface().await.unwrap_or_default();
        let wireless = WirelessProxy::builder(&conn).path(path)?.build().await?;

        if rescan {
            request_scan_and_wait(&wireless).await;
        }

        let active = wireless.active_access_point().await.ok();
        for ap_path in wireless.get_all_access_points().await? {
            let in_use = active.as_ref() == Some(&ap_path);
            let ap = AccessPointProxy::builder(&conn)
                .path(ap_path)?
                .build()
                .await?;
            // An access point can disappear between listing and reading; skip it.
            let Ok(ssid) = ap.ssid().await else { continue };
            let ssid = String::from_utf8_lossy(&ssid).into_owned();
            if ssid.is_empty() {
                continue; // hidden network
            }
            found.push(WifiNetwork {
                ssid,
                strength: ap.strength().await.unwrap_or(0),
                frequency_mhz: ap.frequency().await.unwrap_or(0),
                security: classify_security(
                    ap.flags().await.unwrap_or(0),
                    ap.wpa_flags().await.unwrap_or(0),
                    ap.rsn_flags().await.unwrap_or(0),
                ),
                in_use,
                interface: iface.clone(),
            });
        }
    }
    Ok(dedupe(found))
}

/// Asks for a scan and waits up to ~8 s for it to finish. A refused scan (NetworkManager
/// rate-limits them) is not an error: the cached results are still useful.
async fn request_scan_and_wait(wireless: &WirelessProxy<'_>) {
    let before = wireless.last_scan().await.unwrap_or(0);
    if let Err(e) = wireless.request_scan(HashMap::new()).await {
        tracing::debug!("scan request refused: {e}");
        return;
    }
    for _ in 0..16 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if wireless.last_scan().await.unwrap_or(before) != before {
            return;
        }
    }
}

pub fn classify_security(flags: u32, wpa_flags: u32, rsn_flags: u32) -> WifiSecurity {
    let all = wpa_flags | rsn_flags;
    if all & (SEC_KEY_MGMT_802_1X | SEC_KEY_MGMT_EAP_SUITE_B_192) != 0 {
        WifiSecurity::Enterprise
    } else if rsn_flags & SEC_KEY_MGMT_SAE != 0 {
        WifiSecurity::Wpa3
    } else if rsn_flags & SEC_KEY_MGMT_PSK != 0 {
        WifiSecurity::Wpa2
    } else if wpa_flags & SEC_KEY_MGMT_PSK != 0 {
        WifiSecurity::Wpa
    } else if all & (SEC_KEY_MGMT_OWE | SEC_KEY_MGMT_OWE_TM) != 0 {
        WifiSecurity::Owe
    } else if flags & AP_FLAGS_PRIVACY != 0 {
        WifiSecurity::Wep
    } else {
        WifiSecurity::Open
    }
}

/// Keeps one entry per SSID (the one in use, else the strongest), sorted strongest first.
pub fn dedupe(networks: Vec<WifiNetwork>) -> Vec<WifiNetwork> {
    let mut best: HashMap<String, WifiNetwork> = HashMap::new();
    for n in networks {
        match best.get(&n.ssid) {
            Some(cur) if (cur.in_use, cur.strength) >= (n.in_use, n.strength) => {}
            _ => {
                best.insert(n.ssid.clone(), n);
            }
        }
    }
    let mut out: Vec<_> = best.into_values().collect();
    out.sort_by(|a, b| {
        (b.in_use, b.strength)
            .cmp(&(a.in_use, a.strength))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(ssid: &str, strength: u8, in_use: bool) -> WifiNetwork {
        WifiNetwork {
            ssid: ssid.into(),
            strength,
            frequency_mhz: 2412,
            security: WifiSecurity::Wpa2,
            in_use,
            interface: "wlan0".into(),
        }
    }

    #[test]
    fn security_classification() {
        assert_eq!(classify_security(0, 0, 0), WifiSecurity::Open);
        assert_eq!(classify_security(1, 0, 0), WifiSecurity::Wep);
        assert_eq!(classify_security(1, 0x100, 0), WifiSecurity::Wpa);
        assert_eq!(classify_security(1, 0, 0x188), WifiSecurity::Wpa2);
        // WPA2/WPA3 transition networks advertise both PSK and SAE.
        assert_eq!(classify_security(1, 0, 0x588), WifiSecurity::Wpa3);
        assert_eq!(classify_security(1, 0, 0x288), WifiSecurity::Enterprise);
        assert_eq!(classify_security(0, 0, 0x888), WifiSecurity::Owe);
    }

    #[test]
    fn dedupe_keeps_strongest_and_in_use_first() {
        let out = dedupe(vec![
            net("cafe", 40, false),
            net("cafe", 70, false),
            net("home", 30, true),
            net("home", 90, false),
            net("other", 50, false),
        ]);
        let got: Vec<_> = out.iter().map(|n| (n.ssid.as_str(), n.strength)).collect();
        assert_eq!(got, vec![("home", 30), ("cafe", 70), ("other", 50)]);
        assert!(out[0].in_use);
    }
}
