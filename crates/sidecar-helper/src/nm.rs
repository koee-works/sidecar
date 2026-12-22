//! NetworkManager calls for the networking layer: observing uplinks, checkpoints (the
//! rollback snapshot), reapplying route metrics and addresses, and WireGuard profiles.
//!
//! Everything here is untested on real hardware so far; the policy that drives it lives in
//! `sidecar-net` and is tested there, and `--mock` exercises the same controller.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use sidecar_net::address::UsbObservation;
use sidecar_net::openvpn::{self, OpenVpnConfig};
use sidecar_net::uplink::{classify, DeviceFacts, LinkObservation};
use sidecar_net::vpn::{nm_connection_id, WireGuardConfig};
use sidecar_proto::{Connectivity, VpnKind, VpnProfileInfo};
use zbus::proxy;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::Connection;

/// The USB gadget link to the host.
pub const USB_IFACE: &str = "usb0";

// NMCheckpointCreateFlags
const CP_DELETE_NEW_CONNECTIONS: u32 = 0x02;
const CP_DISCONNECT_NEW_DEVICES: u32 = 0x04;

/// Usable from here up: below it, a device is unmanaged or blocked.
const NM_DEVICE_STATE_DISCONNECTED: u32 = 30;
const NM_DEVICE_STATE_ACTIVATED: u32 = 100;

type Settings = HashMap<String, HashMap<String, OwnedValue>>;

#[proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager"
)]
trait NmCore {
    fn get_devices(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
    fn checkpoint_create(
        &self,
        devices: &[ObjectPath<'_>],
        rollback_timeout: u32,
        flags: u32,
    ) -> zbus::Result<OwnedObjectPath>;
    fn checkpoint_destroy(&self, checkpoint: &ObjectPath<'_>) -> zbus::Result<()>;
    fn checkpoint_rollback(
        &self,
        checkpoint: &ObjectPath<'_>,
    ) -> zbus::Result<HashMap<String, u32>>;
    fn activate_connection(
        &self,
        connection: &ObjectPath<'_>,
        device: &ObjectPath<'_>,
        specific_object: &ObjectPath<'_>,
    ) -> zbus::Result<OwnedObjectPath>;
    fn deactivate_connection(&self, active_connection: &ObjectPath<'_>) -> zbus::Result<()>;
    fn check_connectivity(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn wireless_enabled(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn checkpoints(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
    #[zbus(property)]
    fn active_connections(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Device",
    default_service = "org.freedesktop.NetworkManager"
)]
trait NmDevice {
    fn get_applied_connection(&self, flags: u32) -> zbus::Result<(Settings, u64)>;
    fn reapply(&self, connection: Settings, version_id: u64, flags: u32) -> zbus::Result<()>;
    #[zbus(property)]
    fn device_type(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn interface(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn driver(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn metered(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn ip4_connectivity(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn ip4_config(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(property)]
    fn ip6_config(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(property)]
    fn active_connection(&self) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.IP4Config",
    default_service = "org.freedesktop.NetworkManager"
)]
trait NmIp4 {
    #[zbus(property)]
    fn address_data(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;
    #[zbus(property)]
    fn nameserver_data(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;
    #[zbus(property)]
    fn gateway(&self) -> zbus::Result<String>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.IP6Config",
    default_service = "org.freedesktop.NetworkManager"
)]
trait NmIp6 {
    #[zbus(property)]
    fn gateway(&self) -> zbus::Result<String>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Connection.Active",
    default_service = "org.freedesktop.NetworkManager"
)]
trait NmActive {
    #[zbus(property)]
    fn id(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Settings",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager/Settings"
)]
trait NmSettings {
    fn list_connections(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
    fn add_connection(
        &self,
        connection: HashMap<&str, HashMap<&str, Value<'_>>>,
    ) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Settings.Connection",
    default_service = "org.freedesktop.NetworkManager"
)]
trait NmSettingsConnection {
    fn get_settings(&self) -> zbus::Result<Settings>;
    fn update(&self, properties: Settings) -> zbus::Result<()>;
    fn delete(&self) -> zbus::Result<()>;
}

fn is_null(p: &OwnedObjectPath) -> bool {
    p.as_str() == "/"
}

pub fn connectivity_from_nm(c: u32) -> Connectivity {
    match c {
        1 => Connectivity::None,
        2 => Connectivity::Portal,
        3 => Connectivity::Limited,
        4 => Connectivity::Full,
        _ => Connectivity::Unknown,
    }
}

async fn system() -> Result<Connection> {
    Connection::system()
        .await
        .context("could not reach the system D-Bus")
}

async fn device_by_iface<'a>(conn: &'a Connection, iface: &str) -> Result<NmDeviceProxy<'a>> {
    let nm = NmCoreProxy::new(conn).await?;
    for path in nm.get_devices().await? {
        let dev = NmDeviceProxy::builder(conn).path(path)?.build().await?;
        if dev.interface().await.ok().as_deref() == Some(iface) {
            return Ok(dev);
        }
    }
    Err(anyhow!("NetworkManager has no device {iface}"))
}

/// Everything the controller needs for one round.
pub struct Observation {
    pub links: Vec<LinkObservation>,
    pub usb: UsbObservation,
    pub vpn: Vec<VpnProfileInfo>,
}

pub async fn observe() -> Result<Observation> {
    let conn = system().await?;
    let nm = NmCoreProxy::new(&conn)
        .await
        .context("NetworkManager is not available")?;
    let mut links = Vec::new();
    let mut usb = UsbObservation {
        interface: USB_IFACE.into(),
        ..Default::default()
    };

    for path in nm.get_devices().await? {
        let dev = NmDeviceProxy::builder(&conn).path(path)?.build().await?;
        let iface = dev.interface().await.unwrap_or_default();
        let driver = dev.driver().await.unwrap_or_default();
        let facts = DeviceFacts {
            device_type: dev.device_type().await.unwrap_or(0),
            interface: &iface,
            driver: &driver,
            metered: dev.metered().await.unwrap_or(0),
            is_gadget: iface == USB_IFACE,
            user_marked_hotspot: false,
        };
        let Some(kind) = classify(&facts) else {
            continue;
        };
        let activated = dev.state().await.unwrap_or(0) == NM_DEVICE_STATE_ACTIVATED;

        let mut name = None;
        if let Ok(ac) = dev.active_connection().await {
            if !is_null(&ac) {
                let ac = NmActiveProxy::builder(&conn).path(ac)?.build().await?;
                name = ac.id().await.ok();
            }
        }

        let mut v4_gateway = None;
        let mut addresses = Vec::new();
        if let Ok(p) = dev.ip4_config().await {
            if !is_null(&p) {
                let ip = NmIp4Proxy::builder(&conn).path(p)?.build().await?;
                v4_gateway = ip.gateway().await.ok().filter(|g| !g.is_empty());
                for entry in ip.address_data().await.unwrap_or_default() {
                    let a = entry
                        .get("address")
                        .and_then(|v| String::try_from(v.clone()).ok())
                        .and_then(|s| s.parse::<Ipv4Addr>().ok());
                    let p = entry.get("prefix").and_then(|v| u32::try_from(v).ok());
                    if let (Some(a), Some(p)) = (a, p) {
                        addresses.push((a, p as u8));
                    }
                }
            }
        }
        let mut v6_gateway = None;
        if let Ok(p) = dev.ip6_config().await {
            if !is_null(&p) {
                let ip = NmIp6Proxy::builder(&conn).path(p)?.build().await?;
                v6_gateway = ip.gateway().await.ok().filter(|g| !g.is_empty());
            }
        }

        if iface == USB_IFACE {
            usb.carrier = activated;
            usb.addresses = addresses.clone();
            usb.gateway = v4_gateway.as_deref().and_then(|g| g.parse().ok());
            usb.shared_method = name.as_deref().map(|n| n.contains("(shared)"));
        }

        links.push(LinkObservation {
            kind,
            interface: iface.clone(),
            name,
            carrier: activated,
            has_default_route: v4_gateway.is_some() || v6_gateway.is_some(),
            connectivity: connectivity_from_nm(dev.ip4_connectivity().await.unwrap_or(0)),
        });
    }

    let vpn = wireguard_profiles(&conn).await.unwrap_or_default();
    Ok(Observation { links, usb, vpn })
}

const WG_PREFIX: &str = "sidecar-wg-";
const OVPN_PREFIX: &str = "sidecar-ovpn-";

fn setting_str(s: &Settings, section: &str, key: &str) -> Option<String> {
    s.get(section)
        .and_then(|c| c.get(key))
        .and_then(|v| String::try_from(v.clone()).ok())
}

/// Sidecar's WireGuard and OpenVPN profiles (connection ids `sidecar-wg-*`, `sidecar-ovpn-*`).
async fn wireguard_profiles(conn: &Connection) -> Result<Vec<VpnProfileInfo>> {
    let nm = NmCoreProxy::new(conn).await?;
    let mut active_ids = Vec::new();
    for ac in nm.active_connections().await.unwrap_or_default() {
        let ac = NmActiveProxy::builder(conn).path(ac)?.build().await?;
        if let Ok(id) = ac.id().await {
            active_ids.push(id);
        }
    }
    let mut out = Vec::new();
    for (id, settings) in sidecar_connections(conn).await? {
        let (name, kind, full_tunnel) = if let Some(n) = id.strip_prefix(WG_PREFIX) {
            let full = settings
                .get("wireguard")
                .and_then(|w| w.get("peers"))
                .map(|p| format!("{p:?}"))
                .is_some_and(|s| s.contains("0.0.0.0/0") || s.contains("::/0"));
            (n.to_string(), VpnKind::Wireguard, full)
        } else {
            let n = id.trim_start_matches(OVPN_PREFIX).to_string();
            // Recorded at import time in the connection's user data.
            let full = settings
                .get("user")
                .and_then(|u| u.get("data"))
                .map(|d| format!("{d:?}"))
                .is_some_and(|d| d.contains("sidecar.full-tunnel") && d.contains("yes"));
            (n, VpnKind::Openvpn, full)
        };
        out.push(VpnProfileInfo {
            active: active_ids.contains(&id),
            name,
            kind,
            full_tunnel,
            detail: None,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

async fn sidecar_connections(conn: &Connection) -> Result<Vec<(String, Settings)>> {
    let settings = NmSettingsProxy::new(conn).await?;
    let mut out = Vec::new();
    for path in settings.list_connections().await? {
        let c = NmSettingsConnectionProxy::builder(conn)
            .path(path)?
            .build()
            .await?;
        let Ok(s) = c.get_settings().await else {
            continue;
        };
        let id = setting_str(&s, "connection", "id").unwrap_or_default();
        if id.starts_with(WG_PREFIX) || id.starts_with(OVPN_PREFIX) {
            out.push((id, s));
        }
    }
    Ok(out)
}

async fn find_connection(conn: &Connection, id: &str) -> Result<OwnedObjectPath> {
    let settings = NmSettingsProxy::new(conn).await?;
    for path in settings.list_connections().await? {
        let c = NmSettingsConnectionProxy::builder(conn)
            .path(path.clone())?
            .build()
            .await?;
        let found = c
            .get_settings()
            .await
            .ok()
            .and_then(|s| s.get("connection")?.get("id").cloned())
            .and_then(|v| String::try_from(v).ok());
        if found.as_deref() == Some(id) {
            return Ok(path);
        }
    }
    Err(anyhow!(
        "no VPN profile named {}",
        id.trim_start_matches(WG_PREFIX)
            .trim_start_matches(OVPN_PREFIX)
    ))
}

/// The USB link must never become the host's way out: in shared mode, IPv6 "shared" would
/// send router advertisements (a default route for the host), so it is turned down to
/// link-local. (DHCP's router and DNS options are suppressed in dnsmasq's config, written
/// by `sidecar-configure`.) Takes effect the next time the host plugs in.
pub async fn harden_usb_shared() -> Result<usize> {
    let conn = system().await?;
    let settings = NmSettingsProxy::new(&conn).await?;
    let mut fixed = 0;
    for path in settings.list_connections().await? {
        let c = NmSettingsConnectionProxy::builder(&conn)
            .path(path)?
            .build()
            .await?;
        let Ok(mut s) = c.get_settings().await else {
            continue;
        };
        let iface = setting_str(&s, "connection", "interface-name").unwrap_or_default();
        let v4 = setting_str(&s, "ipv4", "method").unwrap_or_default();
        let v6 = setting_str(&s, "ipv6", "method").unwrap_or_default();
        let Some(method) = sidecar_net::address::usb_ipv6_fix(&iface, &v4, &v6) else {
            continue;
        };
        let id = setting_str(&s, "connection", "id").unwrap_or_default();
        if let Some(sec) = s.get_mut("ipv6") {
            sec.insert("method".into(), owned(Value::from(method))?);
        }
        c.update(s)
            .await
            .map_err(|e| anyhow!("could not update {id}: {e}"))?;
        tracing::info!(
            profile = id,
            "USB link: IPv6 set to {method} so the host gets no route"
        );
        fixed += 1;
    }
    Ok(fixed)
}

/// The NM connection id of an imported profile, whichever kind it is.
async fn profile_id(conn: &Connection, name: &str) -> Result<String> {
    for id in [nm_connection_id(name), openvpn::nm_connection_id(name)] {
        if find_connection(conn, &id).await.is_ok() {
            return Ok(id);
        }
    }
    Err(anyhow!("no VPN profile named {name}"))
}

/// Refuses a name already used by any imported profile.
async fn check_name_free(conn: &Connection, name: &str) -> Result<()> {
    if profile_id(conn, name).await.is_ok() {
        return Err(anyhow!("a VPN profile named {name} already exists"));
    }
    Ok(())
}

// ------------------------------------------------------------------------- checkpoints

/// Snapshot of every device and connection. NetworkManager rolls it back by itself after
/// `timeout` unless destroyed first, so a crashed helper can't leave a bad change behind.
pub async fn checkpoint_create(timeout: Duration) -> Result<OwnedObjectPath> {
    let conn = system().await?;
    let nm = NmCoreProxy::new(&conn).await?;
    nm.checkpoint_create(
        &[],
        timeout.as_secs() as u32,
        CP_DELETE_NEW_CONNECTIONS | CP_DISCONNECT_NEW_DEVICES,
    )
    .await
    .map_err(|e| anyhow!("NetworkManager could not take a snapshot: {e}"))
}

pub async fn checkpoint_destroy(cp: &OwnedObjectPath) -> Result<()> {
    let conn = system().await?;
    NmCoreProxy::new(&conn)
        .await?
        .checkpoint_destroy(&cp.as_ref())
        .await?;
    Ok(())
}

pub async fn checkpoint_rollback(cp: &OwnedObjectPath) -> Result<()> {
    let conn = system().await?;
    let results = NmCoreProxy::new(&conn)
        .await?
        .checkpoint_rollback(&cp.as_ref())
        .await?;
    // 0 = NM_ROLLBACK_RESULT_OK
    let failed: Vec<_> = results.iter().filter(|(_, r)| **r != 0).collect();
    if !failed.is_empty() {
        tracing::warn!(?failed, "some devices did not roll back cleanly");
    }
    Ok(())
}

/// Rolls back checkpoints left by a previous run: an unconfirmed change must not survive a
/// helper restart.
pub async fn rollback_stale_checkpoints() -> Result<usize> {
    let conn = system().await?;
    let nm = NmCoreProxy::new(&conn).await?;
    let stale = nm.checkpoints().await.unwrap_or_default();
    for cp in &stale {
        if let Err(e) = nm.checkpoint_rollback(&cp.as_ref()).await {
            tracing::warn!("could not roll back stale checkpoint {}: {e}", cp.as_str());
        }
    }
    Ok(stale.len())
}

// ------------------------------------------------------------------------- reapply

/// Changes the live configuration of a device without bringing it down (like
/// `nmcli device modify`). Not saved to the profile.
async fn reapply_with(iface: &str, f: impl FnOnce(&mut Settings) -> Result<()>) -> Result<()> {
    let conn = system().await?;
    let dev = device_by_iface(&conn, iface).await?;
    let (mut settings, version) = dev.get_applied_connection(0).await?;
    f(&mut settings)?;
    dev.reapply(settings, version, 0)
        .await
        .map_err(|e| anyhow!("NetworkManager refused to reapply {iface}: {e}"))
}

fn owned(v: Value<'_>) -> Result<OwnedValue> {
    v.try_to_owned().map_err(|e| anyhow!("{e}"))
}

pub async fn set_route_metric(iface: &str, metric: u32) -> Result<()> {
    reapply_with(iface, |s| {
        for family in ["ipv4", "ipv6"] {
            if let Some(sec) = s.get_mut(family) {
                sec.insert("route-metric".into(), owned(Value::I64(metric as i64))?);
            }
        }
        Ok(())
    })
    .await
}

/// Adds a static address next to whatever the profile already has (DHCP lease included).
pub async fn add_address(iface: &str, addr: Ipv4Addr, prefix: u8) -> Result<()> {
    reapply_with(iface, |s| {
        let ipv4 = s.entry("ipv4".into()).or_default();
        let mut data: Vec<HashMap<String, OwnedValue>> = ipv4
            .get("address-data")
            .and_then(|v| Vec::<HashMap<String, OwnedValue>>::try_from(v.clone()).ok())
            .unwrap_or_default();
        let mut entry = HashMap::new();
        entry.insert("address".to_string(), owned(Value::from(addr.to_string()))?);
        entry.insert("prefix".to_string(), owned(Value::U32(prefix as u32))?);
        data.push(entry);
        ipv4.remove("addresses"); // deprecated twin of address-data
        ipv4.insert("address-data".into(), owned(Value::from(data))?);
        Ok(())
    })
    .await
}

// ------------------------------------------------------------------------- WireGuard

/// Linux interface names are at most 15 bytes.
pub fn wg_interface_name(name: &str) -> String {
    let short: String = name.chars().take(12).collect();
    format!("wg-{short}")
}

pub async fn wireguard_add(name: &str, cfg: &WireGuardConfig) -> Result<()> {
    let conn = system().await?;
    check_name_free(&conn, name).await?;
    let id = nm_connection_id(name);
    let iface = wg_interface_name(name);
    for (_, s) in sidecar_connections(&conn).await? {
        let other_iface = s
            .get("connection")
            .and_then(|c| c.get("interface-name"))
            .and_then(|v| String::try_from(v.clone()).ok());
        if other_iface.as_deref() == Some(iface.as_str()) {
            return Err(anyhow!(
                "profile names must differ in their first 12 characters"
            ));
        }
    }

    let mut connection: HashMap<&str, Value> = HashMap::new();
    connection.insert("id", Value::from(id.clone()));
    connection.insert("type", Value::from("wireguard"));
    connection.insert("interface-name", Value::from(iface));
    connection.insert("autoconnect", Value::from(false));

    let mut wg: HashMap<&str, Value> = HashMap::new();
    wg.insert("private-key", Value::from(cfg.private_key.clone()));
    wg.insert("private-key-flags", Value::U32(0));
    // Lets the kill switch tell the tunnel's own encrypted packets apart.
    wg.insert(
        "fwmark",
        Value::U32(sidecar_net::firewall::WIREGUARD_FWMARK),
    );
    if let Some(p) = cfg.listen_port {
        wg.insert("listen-port", Value::U32(p as u32));
    }
    if let Some(m) = cfg.mtu {
        wg.insert("mtu", Value::U32(m));
    }
    let peers: Vec<HashMap<String, Value>> = cfg
        .peers
        .iter()
        .map(|p| {
            let mut m: HashMap<String, Value> = HashMap::new();
            m.insert("public-key".into(), Value::from(p.public_key.clone()));
            m.insert(
                "allowed-ips".into(),
                Value::from(
                    p.allowed_ips
                        .iter()
                        .map(|c| c.to_string())
                        .collect::<Vec<_>>(),
                ),
            );
            if let Some(e) = &p.endpoint {
                m.insert("endpoint".into(), Value::from(e.clone()));
            }
            if let Some(k) = &p.preshared_key {
                m.insert("preshared-key".into(), Value::from(k.clone()));
                m.insert("preshared-key-flags".into(), Value::U32(0));
            }
            if let Some(k) = p.persistent_keepalive {
                m.insert("persistent-keepalive".into(), Value::U32(k as u32));
            }
            m
        })
        .collect();
    wg.insert("peers", Value::from(peers));

    let mut settings = HashMap::new();
    settings.insert("connection", connection);
    settings.insert("wireguard", wg);
    for (family, v4) in [("ipv4", true), ("ipv6", false)] {
        let addrs: Vec<HashMap<String, Value>> = cfg
            .addresses
            .iter()
            .filter(|a| a.is_ipv4() == v4)
            .map(|a| {
                let mut m: HashMap<String, Value> = HashMap::new();
                m.insert("address".into(), Value::from(a.addr().to_string()));
                m.insert("prefix".into(), Value::U32(a.prefix() as u32));
                m
            })
            .collect();
        let dns: Vec<String> = cfg
            .dns
            .iter()
            .filter(|d| d.contains('.') == v4)
            .cloned()
            .collect();
        let mut sec: HashMap<&str, Value> = HashMap::new();
        if addrs.is_empty() {
            sec.insert(
                "method",
                Value::from(if v4 { "disabled" } else { "ignore" }),
            );
        } else {
            sec.insert("method", Value::from("manual"));
            sec.insert("address-data", Value::from(addrs));
            if !dns.is_empty() {
                sec.insert("dns-data", Value::from(dns));
            }
        }
        settings.insert(family, sec);
    }

    NmSettingsProxy::new(&conn)
        .await?
        .add_connection(settings)
        .await
        .map_err(|e| anyhow!("NetworkManager refused the WireGuard profile: {e}"))?;
    Ok(())
}

/// Starts or stops an imported profile (WireGuard or OpenVPN).
pub async fn profile_set_active(name: &str, up: bool) -> Result<()> {
    let conn = system().await?;
    let nm = NmCoreProxy::new(&conn).await?;
    let id = profile_id(&conn, name).await?;
    if up {
        let path = find_connection(&conn, &id).await?;
        let root = ObjectPath::try_from("/")?;
        let ac = nm
            .activate_connection(&path.as_ref(), &root, &root)
            .await
            .map_err(|e| anyhow!("could not start {name}: {e}"))?;
        // Wait for activation (2 = activated, 4 = deactivated).
        let ac = NmActiveProxy::builder(&conn).path(ac)?.build().await?;
        // OpenVPN can take a while to negotiate.
        for _ in 0..120 {
            match ac.state().await {
                Ok(2) => return Ok(()),
                Ok(4) | Err(_) => return Err(anyhow!("{name} failed to start")),
                _ => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
        Err(anyhow!("{name} did not come up within 30 seconds"))
    } else {
        for ac_path in nm.active_connections().await? {
            let ac = NmActiveProxy::builder(&conn)
                .path(ac_path.clone())?
                .build()
                .await?;
            if ac.id().await.ok().as_deref() == Some(id.as_str()) {
                nm.deactivate_connection(&ac_path.as_ref()).await?;
                return Ok(());
            }
        }
        Err(anyhow!("{name} is not running"))
    }
}

/// Deletes an imported profile. Returns true when it was an OpenVPN one (its certificate
/// files are then the caller's to remove).
pub async fn profile_delete(name: &str) -> Result<bool> {
    let conn = system().await?;
    let id = profile_id(&conn, name).await?;
    let path = find_connection(&conn, &id).await?;
    NmSettingsConnectionProxy::builder(&conn)
        .path(path)?
        .build()
        .await?
        .delete()
        .await?;
    Ok(id.starts_with(OVPN_PREFIX))
}

// ------------------------------------------------------------------------- OpenVPN

/// Saves an OpenVPN profile. `files` maps each `vpn.data` key to the root-only file the
/// caller already wrote for the inline certificate or key.
pub async fn openvpn_add(
    name: &str,
    cfg: &OpenVpnConfig,
    files: &[(&str, String)],
    username: Option<&str>,
    password: Option<&str>,
) -> Result<()> {
    let conn = system().await?;
    check_name_free(&conn, name).await?;

    let mut data: HashMap<String, String> = cfg
        .data
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (key, path) in files {
        data.insert((*key).to_string(), path.clone());
    }
    if let Some(u) = username {
        data.insert("username".into(), u.to_string());
    }
    let mut secrets: HashMap<String, String> = HashMap::new();
    if let Some(p) = password {
        secrets.insert("password".into(), p.to_string());
    }

    let mut connection: HashMap<&str, Value> = HashMap::new();
    connection.insert("id", Value::from(openvpn::nm_connection_id(name)));
    connection.insert("type", Value::from("vpn"));
    connection.insert("autoconnect", Value::from(false));

    let mut vpn: HashMap<&str, Value> = HashMap::new();
    vpn.insert("service-type", Value::from(openvpn::NM_SERVICE_TYPE));
    vpn.insert("data", Value::from(data));
    if !secrets.is_empty() {
        vpn.insert("secrets", Value::from(secrets));
    }

    let mut ipv4: HashMap<&str, Value> = HashMap::new();
    ipv4.insert("method", Value::from("auto"));
    if cfg.ignore_pushed_routes {
        ipv4.insert("ignore-auto-routes", Value::from(true));
    }
    if !cfg.routes.is_empty() {
        let routes: Vec<HashMap<String, Value>> = cfg
            .routes
            .iter()
            .map(|r| {
                let mut m: HashMap<String, Value> = HashMap::new();
                m.insert("dest".into(), Value::from(r.addr().to_string()));
                m.insert("prefix".into(), Value::U32(r.prefix() as u32));
                m
            })
            .collect();
        ipv4.insert("route-data", Value::from(routes));
    }
    let mut ipv6: HashMap<&str, Value> = HashMap::new();
    ipv6.insert("method", Value::from("auto"));

    let mut user_data: HashMap<String, String> = HashMap::new();
    user_data.insert(
        "sidecar.full-tunnel".into(),
        if cfg.full_tunnel { "yes" } else { "no" }.into(),
    );
    let mut user: HashMap<&str, Value> = HashMap::new();
    user.insert("data", Value::from(user_data));

    let mut settings = HashMap::new();
    settings.insert("connection", connection);
    settings.insert("vpn", vpn);
    settings.insert("ipv4", ipv4);
    settings.insert("ipv6", ipv6);
    settings.insert("user", user);

    NmSettingsProxy::new(&conn)
        .await?
        .add_connection(settings)
        .await
        .map_err(|e| {
            anyhow!(
                "NetworkManager refused the OpenVPN profile (is network-manager-openvpn installed?): {e}"
            )
        })?;
    Ok(())
}

// ------------------------------------------------------------------- rescue features

/// NetworkManager profile of the rescue hotspot.
pub const RESCUE_ID: &str = "sidecar-rescue";
/// The Pi's address on the rescue hotspot (NetworkManager shared mode hands out the rest).
pub const RESCUE_ADDRESS: &str = sidecar_net::firewall::RESCUE_ADDRESS;
/// Profiles for using a phone's internet over Bluetooth: `sidecar-bt-<address without :>`.
const BT_PREFIX: &str = "sidecar-bt-";

const NM_DEVICE_TYPE_ETHERNET: u32 = 1;
const NM_DEVICE_TYPE_WIFI: u32 = 2;
// NMConnectivityState
const NM_CONNECTIVITY_NONE: u32 = 1;
const NM_CONNECTIVITY_LIMITED: u32 = 3;

async fn active_id(conn: &Connection, ac: &OwnedObjectPath) -> Option<String> {
    if is_null(ac) {
        return None;
    }
    NmActiveProxy::builder(conn)
        .path(ac.clone())
        .ok()?
        .build()
        .await
        .ok()?
        .id()
        .await
        .ok()
}

/// The Pi's IPv4 addresses on `iface` and that network's DNS servers, for a captive portal
/// sign-in session.
pub async fn portal_facts(iface: &str) -> Result<(Vec<Ipv4Addr>, Vec<Ipv4Addr>)> {
    let conn = system().await?;
    let dev = device_by_iface(&conn, iface).await?;
    let p = dev.ip4_config().await?;
    if is_null(&p) {
        return Err(anyhow!("{iface} has no IPv4 address yet"));
    }
    let ip = NmIp4Proxy::builder(&conn).path(p)?.build().await?;
    let addr_of = |entry: &HashMap<String, OwnedValue>| {
        entry
            .get("address")
            .and_then(|v| String::try_from(v.clone()).ok())
            .and_then(|s| s.parse::<Ipv4Addr>().ok())
    };
    let addresses = ip
        .address_data()
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(addr_of)
        .collect();
    let dns = ip
        .nameserver_data()
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(addr_of)
        .collect();
    Ok((addresses, dns))
}

/// Asks NetworkManager to run its connectivity check now (it otherwise waits for its
/// interval), so a finished portal sign-in shows within seconds.
pub async fn check_connectivity() -> Result<()> {
    let conn = system().await?;
    NmCoreProxy::new(&conn).await?.check_connectivity().await?;
    Ok(())
}

/// "Refresh network": rescans Wi-Fi, then asks NetworkManager to bring up the best saved
/// connection on each Wi-Fi and Ethernet device that is down, or up without internet. The
/// USB link and the rescue hotspot are left alone. Returns how many devices it nudged.
pub async fn refresh_uplinks() -> Result<usize> {
    let conn = system().await?;
    let nm = NmCoreProxy::new(&conn).await?;
    let root = ObjectPath::try_from("/")?;
    let mut nudged = 0;
    for path in nm.get_devices().await? {
        let dev = NmDeviceProxy::builder(&conn)
            .path(path.clone())?
            .build()
            .await?;
        let kind = dev.device_type().await.unwrap_or(0);
        if kind != NM_DEVICE_TYPE_WIFI && kind != NM_DEVICE_TYPE_ETHERNET {
            continue;
        }
        if dev.interface().await.ok().as_deref() == Some(USB_IFACE) {
            continue;
        }
        let ac = dev.active_connection().await.unwrap_or_default();
        if active_id(&conn, &ac).await.as_deref() == Some(RESCUE_ID) {
            continue;
        }
        if kind == NM_DEVICE_TYPE_WIFI {
            if let Ok(w) = crate::wifi::WirelessProxy::builder(&conn)
                .path(path.clone())?
                .build()
                .await
            {
                let _ = w.request_scan(HashMap::new()).await;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
        let up = dev.state().await.unwrap_or(0) == NM_DEVICE_STATE_ACTIVATED;
        let c = dev.ip4_connectivity().await.unwrap_or(0);
        if up && c != NM_CONNECTIVITY_NONE && c != NM_CONNECTIVITY_LIMITED {
            continue;
        }
        // "/" as the connection: NetworkManager picks the best saved one for the device.
        match nm.activate_connection(&root, &path.as_ref(), &root).await {
            Ok(_) => nudged += 1,
            Err(e) => tracing::info!("refresh: nothing to bring up on {}: {e}", path.as_str()),
        }
    }
    Ok(nudged)
}

/// NetworkManager's Wi-Fi switch.
pub async fn wifi_enabled() -> Result<bool> {
    let conn = system().await?;
    Ok(NmCoreProxy::new(&conn).await?.wireless_enabled().await?)
}

/// A radio that was just unblocked takes a few seconds before it can be used.
async fn wait_usable(dev: &NmDeviceProxy<'_>) -> Result<()> {
    for _ in 0..30 {
        if dev.state().await.unwrap_or(0) >= NM_DEVICE_STATE_DISCONNECTED {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(anyhow!(
        "The Sidecar's Wi-Fi isn't ready. Try again in a moment, or restart the Sidecar"
    ))
}

/// The first Wi-Fi device's interface name.
async fn wifi_iface(conn: &Connection) -> Result<String> {
    let nm = NmCoreProxy::new(conn).await?;
    for path in nm.get_devices().await? {
        let dev = NmDeviceProxy::builder(conn).path(path)?.build().await?;
        if dev.device_type().await.unwrap_or(0) == NM_DEVICE_TYPE_WIFI {
            return Ok(dev.interface().await?);
        }
    }
    Err(anyhow!("this Sidecar has no Wi-Fi"))
}

async fn find_active(
    conn: &Connection,
    pred: impl Fn(&str) -> bool,
) -> Result<Vec<(OwnedObjectPath, String)>> {
    let nm = NmCoreProxy::new(conn).await?;
    let mut out = Vec::new();
    for ac in nm.active_connections().await? {
        if let Some(id) = active_id(conn, &ac).await {
            if pred(&id) {
                out.push((ac, id));
            }
        }
    }
    Ok(out)
}

pub async fn rescue_hotspot_active() -> Result<bool> {
    let conn = system().await?;
    Ok(!find_active(&conn, |id| id == RESCUE_ID).await?.is_empty())
}

/// Starts the rescue hotspot (writing its profile fresh, so a changed name or password
/// applies) or stops it.
pub async fn rescue_hotspot_set(on: bool, ssid: &str, psk: &str) -> Result<()> {
    let conn = system().await?;
    let nm = NmCoreProxy::new(&conn).await?;
    if !on {
        for (ac, _) in find_active(&conn, |id| id == RESCUE_ID).await? {
            nm.deactivate_connection(&ac.as_ref()).await?;
        }
        return Ok(());
    }
    if let Ok(old) = find_connection(&conn, RESCUE_ID).await {
        let _ = NmSettingsConnectionProxy::builder(&conn)
            .path(old)?
            .build()
            .await?
            .delete()
            .await;
    }
    let iface = wifi_iface(&conn).await?;
    let dev = device_by_iface(&conn, &iface).await?;
    wait_usable(&dev).await?;
    let mut connection: HashMap<&str, Value> = HashMap::new();
    connection.insert("id", Value::from(RESCUE_ID));
    connection.insert("type", Value::from("802-11-wireless"));
    connection.insert("interface-name", Value::from(iface.clone()));
    connection.insert("autoconnect", Value::from(false));
    let mut wifi: HashMap<&str, Value> = HashMap::new();
    wifi.insert("ssid", Value::from(ssid.as_bytes().to_vec()));
    wifi.insert("mode", Value::from("ap"));
    wifi.insert("band", Value::from("bg"));
    let mut sec: HashMap<&str, Value> = HashMap::new();
    sec.insert("key-mgmt", Value::from("wpa-psk"));
    sec.insert("psk", Value::from(psk));
    sec.insert("proto", Value::from(vec!["rsn"]));
    sec.insert("pairwise", Value::from(vec!["ccmp"]));
    sec.insert("group", Value::from(vec!["ccmp"]));
    let mut addr: HashMap<String, Value> = HashMap::new();
    addr.insert("address".into(), Value::from(RESCUE_ADDRESS));
    addr.insert("prefix".into(), Value::U32(24));
    let mut v4: HashMap<&str, Value> = HashMap::new();
    v4.insert("method", Value::from("shared"));
    v4.insert("address-data", Value::from(vec![addr]));
    let mut v6: HashMap<&str, Value> = HashMap::new();
    v6.insert("method", Value::from("ignore"));
    let mut settings = HashMap::new();
    settings.insert("connection", connection);
    settings.insert("802-11-wireless", wifi);
    settings.insert("802-11-wireless-security", sec);
    settings.insert("ipv4", v4);
    settings.insert("ipv6", v6);
    let path = NmSettingsProxy::new(&conn)
        .await?
        .add_connection(settings)
        .await
        .map_err(|e| plain("the rescue hotspot's profile", e, HOTSPOT_FAILED))?;
    let root = ObjectPath::try_from("/")?;
    nm.activate_connection(&path.as_ref(), dev.inner().path(), &root)
        .await
        .map_err(|e| plain("starting the rescue hotspot", e, HOTSPOT_FAILED))?;
    Ok(())
}

const HOTSPOT_FAILED: &str =
    "The rescue hotspot couldn't start. Try again in a moment, or restart the Sidecar";
const TETHER_FAILED: &str =
    "The phone didn't share its internet. Turn on Bluetooth tethering on the phone";

/// Logs what NetworkManager said and gives the owner a message they can act on.
fn plain(what: &str, e: zbus::Error, message: &'static str) -> anyhow::Error {
    tracing::warn!("{what}: {e}");
    anyhow!(message)
}

fn bt_id(address: &str) -> String {
    format!(
        "{BT_PREFIX}{}",
        address.replace(':', "").to_ascii_lowercase()
    )
}

/// The phone whose internet is in use over Bluetooth, if any (as `sidecar-bt-…` ids).
pub async fn bt_pan_active() -> Result<Vec<String>> {
    let conn = system().await?;
    Ok(find_active(&conn, |id| id.starts_with(BT_PREFIX))
        .await?
        .into_iter()
        .map(|(_, id)| id)
        .collect())
}

pub fn bt_pan_matches(active_ids: &[String], address: &str) -> bool {
    active_ids.iter().any(|id| *id == bt_id(address))
}

/// Uses a paired phone's internet over Bluetooth (PAN), or stops using any.
pub async fn bt_pan_set(address: Option<&str>) -> Result<()> {
    let conn = system().await?;
    let nm = NmCoreProxy::new(&conn).await?;
    for (ac, _) in find_active(&conn, |id| id.starts_with(BT_PREFIX)).await? {
        nm.deactivate_connection(&ac.as_ref()).await?;
    }
    let Some(address) = address else {
        return Ok(());
    };
    let id = bt_id(address);
    let path = match find_connection(&conn, &id).await {
        Ok(p) => p,
        Err(_) => {
            let bdaddr: Vec<u8> = address
                .split(':')
                .map(|h| u8::from_str_radix(h, 16))
                .collect::<Result<_, _>>()
                .map_err(|_| anyhow!("bad Bluetooth address"))?;
            let mut connection: HashMap<&str, Value> = HashMap::new();
            connection.insert("id", Value::from(id.clone()));
            connection.insert("type", Value::from("bluetooth"));
            connection.insert("autoconnect", Value::from(false));
            let mut bt: HashMap<&str, Value> = HashMap::new();
            bt.insert("bdaddr", Value::from(bdaddr));
            bt.insert("type", Value::from("panu"));
            let mut v4: HashMap<&str, Value> = HashMap::new();
            v4.insert("method", Value::from("auto"));
            let mut v6: HashMap<&str, Value> = HashMap::new();
            v6.insert("method", Value::from("auto"));
            let mut settings = HashMap::new();
            settings.insert("connection", connection);
            settings.insert("bluetooth", bt);
            settings.insert("ipv4", v4);
            settings.insert("ipv6", v6);
            NmSettingsProxy::new(&conn)
                .await?
                .add_connection(settings)
                .await
                .map_err(|e| plain("the Bluetooth internet profile", e, TETHER_FAILED))?
        }
    };
    let root = ObjectPath::try_from("/")?;
    let ac = nm
        .activate_connection(&path.as_ref(), &root, &root)
        .await
        .map_err(|e| plain("Bluetooth tethering", e, TETHER_FAILED))?;
    let ac = NmActiveProxy::builder(&conn).path(ac)?.build().await?;
    for _ in 0..80 {
        match ac.state().await {
            Ok(2) => return Ok(()),
            Ok(4) | Err(_) => return Err(anyhow!(TETHER_FAILED)),
            _ => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    }
    Err(anyhow!("the phone didn't answer within 20 seconds"))
}

/// Deletes the saved Bluetooth internet profile of a phone that was forgotten.
pub async fn bt_pan_forget(address: &str) -> Result<()> {
    let conn = system().await?;
    if let Ok(path) = find_connection(&conn, &bt_id(address)).await {
        NmSettingsConnectionProxy::builder(&conn)
            .path(path)?
            .build()
            .await?
            .delete()
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_values() {
        assert_eq!(wg_interface_name("home"), "wg-home");
        assert!(wg_interface_name("a-very-long-profile-name").len() <= 15);
        assert_eq!(connectivity_from_nm(2), Connectivity::Portal);
        assert_eq!(connectivity_from_nm(0), Connectivity::Unknown);
    }
}
