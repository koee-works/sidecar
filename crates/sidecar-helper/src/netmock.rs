//! A simulated network for `--mock`: stateful, so the dashboard can exercise joining Wi-Fi,
//! VPN profiles, confirmation and rollback without a Pi.
//!
//! Magic inputs for trying failure paths:
//! - Wi-Fi password `wrongpassword`: joining fails (and is rolled back at once).
//! - SSID `Captive Cafe`: joins, but sits behind a captive portal. After a sign-in session
//!   has been open for 15 s, the mock pretends the user signed in.
//! - SSID starting with `Dead`: joins, but has no internet.

use std::net::Ipv4Addr;
use std::sync::Mutex;

use anyhow::{bail, Result};
use sidecar_net::address::UsbObservation;
use sidecar_net::uplink::LinkObservation;
use sidecar_net::vpn::{tailscale_detail, TailscalePrefs};
use sidecar_net::zerotier::ZtNetwork;
use sidecar_proto::{
    Connectivity, InterfaceKind, NetworkInterface, NetworkSummary, Response, UplinkKind, VpnKind,
    VpnProfileInfo, WifiNetwork, WifiSecurity,
};

#[derive(Debug, Clone)]
pub struct MockState {
    pub links: Vec<LinkObservation>,
    pub usb: UsbObservation,
    /// Imported WireGuard and OpenVPN profiles: (name, kind, active, full tunnel).
    pub profiles: Vec<(String, VpnKind, bool, bool)>,
    pub netbird_logged_in: bool,
    pub netbird_up: bool,
    pub tailscale: TailscalePrefs,
    pub tailscale_logged_in: bool,
    pub zerotier: Vec<ZtNetwork>,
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
            profiles: Vec::new(),
            netbird_logged_in: false,
            netbird_up: false,
            tailscale: TailscalePrefs {
                want_running: true,
                ..Default::default()
            },
            tailscale_logged_in: true,
            zerotier: Vec::new(),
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
                .profiles
                .iter()
                .map(|(n, k, a, f)| VpnProfileInfo {
                    name: n.clone(),
                    kind: *k,
                    active: *a,
                    full_tunnel: *f,
                    detail: None,
                })
                .collect();
            v.extend(s.zerotier.iter().map(|n| VpnProfileInfo {
                name: n.id.clone(),
                kind: VpnKind::Zerotier,
                active: n.connected(),
                full_tunnel: n.allow_default,
                detail: Some(n.detail(Some(Self::ZT_ADDRESS))),
            }));
            v.insert(
                0,
                VpnProfileInfo {
                    name: "netbird".into(),
                    kind: VpnKind::Netbird,
                    active: s.netbird_up,
                    full_tunnel: false,
                    detail: None,
                },
            );
            v.insert(
                0,
                VpnProfileInfo {
                    name: "tailscale".into(),
                    kind: VpnKind::Tailscale,
                    active: s.tailscale.want_running && s.tailscale_logged_in,
                    detail: tailscale_detail(&s.tailscale),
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

    pub fn profile_add(&self, name: &str, kind: VpnKind, full_tunnel: bool) -> Result<()> {
        self.with(|s| {
            if s.profiles.iter().any(|p| p.0 == name) {
                bail!("a VPN profile named {name} already exists");
            }
            s.profiles.push((name.into(), kind, false, full_tunnel));
            Ok(())
        })
    }

    pub fn profile_set_active(&self, name: &str, up: bool) -> Result<()> {
        self.with(|s| match s.profiles.iter_mut().find(|p| p.0 == name) {
            Some(p) => {
                p.2 = up;
                Ok(())
            }
            None => bail!("no VPN profile named {name}"),
        })
    }

    pub fn profile_delete(&self, name: &str) -> Result<()> {
        self.with(|s| {
            let before = s.profiles.len();
            s.profiles.retain(|p| p.0 != name);
            if s.profiles.len() == before {
                bail!("no VPN profile named {name}");
            }
            Ok(())
        })
    }

    /// With a setup key: logs in and connects. Without: answers with a sign-in link, and the
    /// "browser sign-in" completes at once.
    pub fn netbird_login(&self, setup_key: Option<&str>) -> (bool, Option<String>, Option<String>) {
        self.with(|s| {
            s.netbird_logged_in = true;
            s.netbird_up = true;
            match setup_key {
                Some(_) => (false, None, None),
                None => (
                    true,
                    Some("https://login.netbird.io/activate?user_code=MOCK-CODE".into()),
                    Some("MOCK-CODE".into()),
                ),
            }
        })
    }

    pub fn netbird_set_up(&self, up: bool) -> Result<()> {
        self.with(|s| {
            if up && !s.netbird_logged_in {
                bail!("NetBird isn't logged in yet: connect it with a setup key or sign-in first");
            }
            s.netbird_up = up;
            Ok(())
        })
    }

    pub const ZT_ADDRESS: &'static str = "a1b2c3d4e5";

    /// Joins a simulated ZeroTier network. Ids starting `0000` wait for approval; ids
    /// starting `bad` hand out a route over the USB link.
    pub fn zerotier_join(&self, id: &str, allow_default: bool) {
        self.with(|s| {
            s.zerotier.retain(|n| n.id != id);
            let (status, routes) = if id.starts_with("0000") {
                ("ACCESS_DENIED", vec![])
            } else if id.starts_with("bad") {
                ("OK", vec!["10.0.0.0/8".parse().unwrap()])
            } else {
                ("OK", vec!["10.147.17.0/24".parse().unwrap()])
            };
            s.zerotier.push(ZtNetwork {
                id: id.into(),
                name: "mocknet".into(),
                status: status.into(),
                allow_default,
                assigned: vec!["10.147.17.5/24".parse().unwrap()],
                routes,
            });
        })
    }

    pub fn zerotier_leave(&self, id: &str) -> Result<()> {
        self.with(|s| {
            let before = s.zerotier.len();
            s.zerotier.retain(|n| n.id != id);
            if s.zerotier.len() == before {
                bail!("not a member of ZeroTier network {id}");
            }
            Ok(())
        })
    }

    /// Simulated `tailscale up`: switching servers logs out, and an auth key logs straight in.
    pub fn tailscale_up(
        &self,
        login_server: Option<&str>,
        auth_key: Option<&str>,
    ) -> (String, Option<String>) {
        self.with(|s| {
            let (patch, switching) = crate::tsctl::up_patch(&s.tailscale.control_url, login_server);
            if switching {
                s.tailscale_logged_in = false;
                s.tailscale.control_url = patch["ControlURL"].as_str().unwrap_or("").into();
            }
            s.tailscale.want_running = true;
            if auth_key.is_some() {
                s.tailscale_logged_in = true;
            }
            if s.tailscale_logged_in {
                ("Running".into(), None)
            } else {
                let base = if sidecar_net::vpn::is_custom_control(&s.tailscale.control_url) {
                    s.tailscale.control_url.trim_end_matches('/').to_string()
                } else {
                    "https://login.tailscale.com".into()
                };
                ("NeedsLogin".into(), Some(format!("{base}/register/mock")))
            }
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
