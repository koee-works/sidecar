//! A simulated network for `--mock`: stateful, so the dashboard can exercise joining Wi-Fi,
//! VPN profiles, confirmation and rollback without a Pi.
//!
//! Magic inputs for trying failure paths:
//! - Wi-Fi password `wrongpassword`: joining fails (and is rolled back at once).
//! - SSID `Captive Cafe`: joins, but sits behind a captive portal.
//! - SSID starting with `Dead`: joins, but has no internet.

use std::net::Ipv4Addr;
use std::sync::Mutex;

use anyhow::{bail, Result};
use sidecar_net::address::UsbObservation;
use sidecar_net::uplink::LinkObservation;
use sidecar_net::vpn::{TailscalePrefs, WireGuardConfig};
use sidecar_proto::{
    Connectivity, InterfaceKind, NetworkInterface, NetworkSummary, Response, UplinkKind, VpnKind,
    VpnProfileInfo, WifiNetwork, WifiSecurity,
};

#[derive(Debug, Clone)]
pub struct MockState {
    pub links: Vec<LinkObservation>,
    pub usb: UsbObservation,
    /// (name, active, full tunnel)
    pub wireguard: Vec<(String, bool, bool)>,
    pub tailscale: TailscalePrefs,
    pub tailscale_logged_in: bool,
    pub metrics: Vec<(String, u32)>,
}

impl Default for MockState {
    fn default() -> Self {
        MockState {
            links: vec![
                link(
                    UplinkKind::KnownWifi,
                    "wlan0",
                    Some("Home"),
                    true,
                    true,
                    Connectivity::Full,
                ),
                link(
                    UplinkKind::Ethernet,
                    "eth0",
                    None,
                    false,
                    false,
                    Connectivity::None,
                ),
                link(
                    UplinkKind::HostShared,
                    "usb0",
                    Some("USB Gadget (shared)"),
                    true,
                    false,
                    Connectivity::None,
                ),
            ],
            usb: UsbObservation {
                interface: "usb0".into(),
                carrier: true,
                addresses: vec![(Ipv4Addr::new(10, 12, 194, 1), 28)],
                gateway: None,
                shared_method: Some(true),
            },
            wireguard: Vec::new(),
            tailscale: TailscalePrefs {
                want_running: true,
                ..Default::default()
            },
            tailscale_logged_in: true,
            metrics: Vec::new(),
        }
    }
}

fn link(
    kind: UplinkKind,
    iface: &str,
    name: Option<&str>,
    carrier: bool,
    route: bool,
    connectivity: Connectivity,
) -> LinkObservation {
    LinkObservation {
        kind,
        interface: iface.into(),
        name: name.map(Into::into),
        carrier,
        has_default_route: route,
        connectivity,
    }
}

#[derive(Debug, Default)]
pub struct MockNet {
    state: Mutex<MockState>,
}

impl MockNet {
    pub fn snapshot(&self) -> MockState {
        self.state.lock().unwrap().clone()
    }

    pub fn restore(&self, s: MockState) {
        *self.state.lock().unwrap() = s;
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut MockState) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }

    pub fn vpn_profiles(&self) -> Vec<VpnProfileInfo> {
        self.with(|s| {
            let mut v: Vec<_> = s
                .wireguard
                .iter()
                .map(|(n, a, f)| VpnProfileInfo {
                    name: n.clone(),
                    kind: VpnKind::Wireguard,
                    active: *a,
                    full_tunnel: *f,
                })
                .collect();
            v.insert(
                0,
                VpnProfileInfo {
                    name: "tailscale".into(),
                    kind: VpnKind::Tailscale,
                    active: s.tailscale.want_running && s.tailscale_logged_in,
                    full_tunnel: !s.tailscale.exit_node_ip.is_empty()
                        || !s.tailscale.exit_node_id.is_empty(),
                },
            );
            v
        })
    }

    /// Makes the static sample answers (Wi-Fi list, Tailscale status) match this state.
    pub fn adjust(&self, resp: Response) -> Response {
        self.with(|s| match resp {
            Response::WifiList { mut networks } => {
                let current = s
                    .links
                    .iter()
                    .find(|l| l.interface == "wlan0" && l.carrier)
                    .and_then(|l| l.name.clone());
                for n in &mut networks {
                    n.in_use = Some(&n.ssid) == current.as_ref();
                }
                if let Some(ssid) = current {
                    if !networks.iter().any(|n| n.ssid == ssid) {
                        networks.insert(
                            0,
                            WifiNetwork {
                                ssid,
                                strength: 70,
                                frequency_mhz: 2437,
                                security: WifiSecurity::Wpa2,
                                in_use: true,
                                interface: "wlan0".into(),
                            },
                        );
                    }
                }
                networks.sort_by_key(|n| std::cmp::Reverse((n.in_use, n.strength)));
                Response::WifiList { networks }
            }
            Response::TailscaleStatus(mut t) => {
                if !s.tailscale.want_running {
                    t.backend_state = "Stopped".into();
                } else if !s.tailscale_logged_in {
                    t.backend_state = "NeedsLogin".into();
                }
                Response::TailscaleStatus(t)
            }
            other => other,
        })
    }

    pub fn wifi_connect(&self, ssid: &str, passphrase: Option<&str>) -> Result<()> {
        if passphrase == Some("wrongpassword") {
            bail!("could not join \"{ssid}\": wrong password, or the network refused the Pi");
        }
        let connectivity = if ssid == "Captive Cafe" {
            Connectivity::Portal
        } else if ssid.starts_with("Dead") {
            Connectivity::None
        } else {
            Connectivity::Full
        };
        self.with(|s| {
            if let Some(w) = s.links.iter_mut().find(|l| l.interface == "wlan0") {
                w.name = Some(ssid.into());
                w.carrier = true;
                w.has_default_route = true;
                w.connectivity = connectivity;
            }
        });
        Ok(())
    }

    pub fn wireguard_add(&self, name: &str, cfg: &WireGuardConfig) -> Result<()> {
        self.with(|s| {
            if s.wireguard.iter().any(|(n, _, _)| n == name) {
                bail!("a VPN profile named {name} already exists");
            }
            s.wireguard.push((name.into(), false, cfg.full_tunnel()));
            Ok(())
        })
    }

    pub fn wireguard_set_active(&self, name: &str, up: bool) -> Result<()> {
        self.with(
            |s| match s.wireguard.iter_mut().find(|(n, _, _)| n == name) {
                Some(p) => {
                    p.1 = up;
                    Ok(())
                }
                None => bail!("no VPN profile named {name}"),
            },
        )
    }

    pub fn wireguard_delete(&self, name: &str) -> Result<()> {
        self.with(|s| {
            let before = s.wireguard.len();
            s.wireguard.retain(|(n, _, _)| n != name);
            if s.wireguard.len() == before {
                bail!("no VPN profile named {name}");
            }
            Ok(())
        })
    }

    pub fn tailscale_patch(&self, patch: &serde_json::Value) {
        self.with(|s| {
            let set =
                |k: &str| patch.get(format!("{k}Set")).and_then(|v| v.as_bool()) == Some(true);
            let b = |k: &str| patch.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
            let st = |k: &str| {
                patch
                    .get(k)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            if set("WantRunning") {
                s.tailscale.want_running = b("WantRunning");
            }
            if set("RouteAll") {
                s.tailscale.route_all = b("RouteAll");
            }
            if set("ExitNodeID") {
                s.tailscale.exit_node_id = st("ExitNodeID");
            }
            if set("ExitNodeIP") {
                s.tailscale.exit_node_ip = st("ExitNodeIP");
            }
            if set("ExitNodeAllowLANAccess") {
                s.tailscale.exit_node_allow_lan_access = b("ExitNodeAllowLANAccess");
            }
        })
    }

    /// The interface list part of the status, in the same shape the real helper reports.
    pub fn summary(&self) -> NetworkSummary {
        self.with(|s| {
            let interfaces = s
                .links
                .iter()
                .map(|l| {
                    let kind = match l.kind {
                        UplinkKind::Ethernet => InterfaceKind::Ethernet,
                        UplinkKind::KnownWifi | UplinkKind::PhoneHotspot => InterfaceKind::Wifi,
                        UplinkKind::HostShared => InterfaceKind::UsbHost,
                    };
                    let ipv4 = if l.interface == "usb0" {
                        s.usb
                            .addresses
                            .iter()
                            .map(|(a, p)| format!("{a}/{p}"))
                            .collect()
                    } else if l.carrier {
                        vec!["192.168.1.42/24".into()]
                    } else {
                        vec![]
                    };
                    NetworkInterface {
                        name: l.interface.clone(),
                        kind,
                        state: if l.carrier {
                            "connected"
                        } else {
                            "unavailable"
                        }
                        .into(),
                        connection: l.name.clone(),
                        ipv4,
                        gateway: if l.interface == "usb0" {
                            s.usb.gateway.map(|g| g.to_string())
                        } else {
                            l.has_default_route.then(|| "192.168.1.1".into())
                        },
                    }
                })
                .collect();
            NetworkSummary {
                interfaces,
                primary: None,
                connectivity: "unknown".into(),
                ..Default::default()
            }
        })
    }
}
