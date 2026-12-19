//! Network status and joining Wi-Fi, through NetworkManager's D-Bus API.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use sidecar_proto::{InterfaceKind, NetworkInterface, NetworkSummary};
use zbus::proxy;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::Connection;

use crate::wifi::{
    AccessPointProxy, DeviceProxy, NetworkManagerProxy, WirelessProxy, NM_DEVICE_TYPE_WIFI,
};

/// Interface name of the USB link to the host (set by rpi-usb-gadget).
const USB_IFACE: &str = "usb0";

#[proxy(
    interface = "org.freedesktop.NetworkManager.Connection.Active",
    default_service = "org.freedesktop.NetworkManager"
)]
trait ActiveConnection {
    #[zbus(property)]
    fn id(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn devices(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.IP4Config",
    default_service = "org.freedesktop.NetworkManager"
)]
trait Ip4Config {
    #[zbus(property)]
    fn address_data(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;
    #[zbus(property)]
    fn gateway(&self) -> zbus::Result<String>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Settings.Connection",
    default_service = "org.freedesktop.NetworkManager"
)]
trait SettingsConnection {
    fn delete(&self) -> zbus::Result<()>;
}

pub fn device_state_name(state: u32) -> &'static str {
    match state {
        10 => "unmanaged",
        20 => "unavailable",
        30 => "disconnected",
        40..=90 => "connecting",
        100 => "connected",
        110 => "disconnecting",
        120 => "failed",
        _ => "unknown",
    }
}

pub fn connectivity_name(c: u32) -> &'static str {
    match c {
        1 => "none",
        2 => "portal",
        3 => "limited",
        4 => "full",
        _ => "unknown",
    }
}

/// NMDeviceType → our coarse kind.
pub fn kind_for(device_type: u32, iface: &str) -> Option<InterfaceKind> {
    if iface == USB_IFACE {
        return Some(InterfaceKind::UsbHost);
    }
    match device_type {
        1 => Some(InterfaceKind::Ethernet),
        2 => Some(InterfaceKind::Wifi),
        16 | 29 => Some(InterfaceKind::Vpn), // tun, wireguard
        32 => None,                          // loopback
        _ => Some(InterfaceKind::Other),
    }
}

fn is_null(p: &OwnedObjectPath) -> bool {
    p.as_str() == "/"
}

pub async fn status() -> Result<NetworkSummary> {
    let conn = Connection::system()
        .await
        .context("could not reach the system D-Bus")?;
    let nm = NetworkManagerProxy::new(&conn)
        .await
        .context("NetworkManager is not available")?;

    let primary_ac = nm.primary_connection().await.ok().filter(|p| !is_null(p));
    let mut primary = None;
    let mut interfaces = Vec::new();

    for path in nm.get_devices().await? {
        let dev = DeviceProxy::builder(&conn)
            .path(path.clone())?
            .build()
            .await?;
        let name = dev.interface().await.unwrap_or_default();
        let Some(kind) = kind_for(dev.device_type().await.unwrap_or(0), &name) else {
            continue;
        };
        if name == "lo" {
            continue;
        }

        let mut connection = None;
        if let Ok(ac_path) = dev.active_connection().await {
            if !is_null(&ac_path) {
                if primary_ac.as_ref() == Some(&ac_path) {
                    primary = Some(name.clone());
                }
                let ac = ActiveConnectionProxy::builder(&conn)
                    .path(ac_path)?
                    .build()
                    .await?;
                connection = ac.id().await.ok();
            }
        }

        let (mut ipv4, mut gateway) = (Vec::new(), None);
        if let Ok(ip_path) = dev.ip4_config().await {
            if !is_null(&ip_path) {
                let ip = Ip4ConfigProxy::builder(&conn)
                    .path(ip_path)?
                    .build()
                    .await?;
                for entry in ip.address_data().await.unwrap_or_default() {
                    let addr = entry
                        .get("address")
                        .and_then(|v| String::try_from(v.clone()).ok());
                    let prefix = entry.get("prefix").and_then(|v| u32::try_from(v).ok());
                    if let (Some(a), Some(p)) = (addr, prefix) {
                        ipv4.push(format!("{a}/{p}"));
                    }
                }
                gateway = ip.gateway().await.ok().filter(|g| !g.is_empty());
            }
        }

        interfaces.push(NetworkInterface {
            name,
            kind,
            state: device_state_name(dev.state().await.unwrap_or(0)).into(),
            connection,
            ipv4,
            gateway,
        });
    }
    interfaces.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(NetworkSummary {
        interfaces,
        primary,
        connectivity: connectivity_name(nm.connectivity().await.unwrap_or(0)).into(),
        // The networking controller (netctl) fills in the rest.
        ..Default::default()
    })
}

/// Joins a visible Wi-Fi network and waits until it is connected (or fails, in which case
/// the new connection profile is removed again).
pub async fn wifi_connect(ssid: &str, passphrase: Option<&str>) -> Result<()> {
    let conn = Connection::system()
        .await
        .context("could not reach the system D-Bus")?;
    let nm = NetworkManagerProxy::new(&conn)
        .await
        .context("NetworkManager is not available")?;

    // Find the strongest access point with this SSID, and the device that sees it.
    let mut best: Option<(u8, OwnedObjectPath, OwnedObjectPath)> = None;
    for path in nm.get_devices().await? {
        let dev = DeviceProxy::builder(&conn)
            .path(path.clone())?
            .build()
            .await?;
        if dev.device_type().await? != NM_DEVICE_TYPE_WIFI {
            continue;
        }
        let wireless = WirelessProxy::builder(&conn)
            .path(path.clone())?
            .build()
            .await?;
        for ap_path in wireless.get_all_access_points().await? {
            let ap = AccessPointProxy::builder(&conn)
                .path(ap_path.clone())?
                .build()
                .await?;
            if ap.ssid().await.ok().as_deref() != Some(ssid.as_bytes()) {
                continue;
            }
            let strength = ap.strength().await.unwrap_or(0);
            if best.as_ref().is_none_or(|(s, _, _)| strength > *s) {
                best = Some((strength, path.clone(), ap_path));
            }
        }
    }
    let Some((_, device, ap)) = best else {
        bail!("\"{ssid}\" is not in range. Scan again and pick a network from the list.");
    };

    // Minimal settings: NetworkManager fills in the security type from the access point.
    let mut connection: HashMap<&str, Value> = HashMap::new();
    connection.insert("type", Value::from("802-11-wireless"));
    connection.insert("id", Value::from(ssid));
    let mut wireless: HashMap<&str, Value> = HashMap::new();
    wireless.insert("ssid", Value::from(ssid.as_bytes().to_vec()));
    let mut settings = HashMap::new();
    settings.insert("connection", connection);
    settings.insert("802-11-wireless", wireless);
    if let Some(p) = passphrase {
        let mut security: HashMap<&str, Value> = HashMap::new();
        security.insert("psk", Value::from(p));
        settings.insert("802-11-wireless-security", security);
    }

    let (profile, active) = nm
        .add_and_activate_connection(settings, &ObjectPath::from(&device), &ObjectPath::from(&ap))
        .await
        .map_err(|e| anyhow!("NetworkManager refused the connection: {e}"))?;

    let ac = ActiveConnectionProxy::builder(&conn)
        .path(active)?
        .build()
        .await?;
    let mut outcome = Err(anyhow!("timed out after 30 seconds"));
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        match ac.state().await {
            Ok(2) => {
                outcome = Ok(());
                break;
            }
            // Deactivated, or the object vanished: the attempt failed.
            Ok(4) | Err(_) => {
                outcome = Err(anyhow!("wrong password, or the network refused the Pi"));
                break;
            }
            _ => {}
        }
    }
    if let Err(e) = outcome {
        if let Ok(p) = SettingsConnectionProxy::builder(&conn).path(profile) {
            if let Ok(p) = p.build().await {
                let _ = p.delete().await;
            }
        }
        bail!("could not join \"{ssid}\": {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(device_state_name(100), "connected");
        assert_eq!(device_state_name(70), "connecting");
        assert_eq!(connectivity_name(4), "full");
        assert_eq!(kind_for(1, "usb0"), Some(InterfaceKind::UsbHost));
        assert_eq!(kind_for(1, "eth0"), Some(InterfaceKind::Ethernet));
        assert_eq!(kind_for(2, "wlan0"), Some(InterfaceKind::Wifi));
        assert_eq!(kind_for(29, "wg0"), Some(InterfaceKind::Vpn));
        assert_eq!(kind_for(32, "lo"), None);
    }
}
