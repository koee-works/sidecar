//! Sidecar's own nftables table: who may reach the dashboard, and the VPN kill switch.
//!
//! The helper never runs programs, so it only renders the ruleset to a root-only file;
//! a systemd path unit (`sidecar-firewall.path`) loads it with `nft -f`. The file replaces
//! the whole `inet sidecar` table in one transaction, and touches nothing else.
//!
//! - **Dashboard:** TCP 80/443 and UDP 443 answer only on loopback, the USB link and
//!   `tailscale0`, unless the user opts in to "also answer on Wi-Fi and other networks".
//! - **Kill switch:** while the user wants a full-tunnel VPN on, the Pi's own traffic may
//!   leave only through a tunnel. Allowed besides: loopback, the USB link, the VPN daemons'
//!   own traffic (so tunnels can reconnect), DHCP, link-local, and the local network (not
//!   its DNS). If the tunnel drops, traffic is refused instead of leaking.
//! - **Captive portal sign-in:** the sign-in proxy's port answers on the USB link only. While
//!   a sign-in is open, the proxy's own traffic may leave through the portal network (also
//!   past the kill switch, so the VPN can reconnect once signed in), and nowhere else.

use std::collections::BTreeSet;

use sidecar_proto::VpnProfileInfo;

use crate::portal::{PROXY_CGROUP, PROXY_PORT};

/// Firewall mark Sidecar puts on its WireGuard connections' encrypted packets.
pub const WIREGUARD_FWMARK: u32 = 0x5c1de;
/// tailscaled marks its own control, DERP and WireGuard sockets with this (mask 0xff0000).
pub const TAILSCALE_BYPASS_MARK: u32 = 0x80000;
/// NetBird's client marks its own sockets with this.
pub const NETBIRD_FWMARK: u32 = 0x1bd00;

/// Daemons whose own sockets may use the uplink while the kill switch holds. Each is
/// matched by its cgroup; one that isn't running must be left out, or `nft` refuses the
/// whole file. NetworkManager covers its DHCP, connectivity check, endpoint name lookups,
/// and the OpenVPN processes it starts.
pub const VPN_DAEMON_CGROUPS: &[&str] = &[
    "system.slice/NetworkManager.service",
    "system.slice/tailscaled.service",
    "system.slice/netbird.service",
    "system.slice/zerotier-one.service",
];

/// The Pi's address on its rescue hotspot, and the port sidecar-web serves the rescue page
/// on there. Port 80 on that address is redirected to it.
pub const RESCUE_ADDRESS: &str = "10.42.99.1";
pub const RESCUE_PAGE_PORT: u16 = 8099;

/// Interface name patterns of tunnels Sidecar can bring up.
pub const TUNNEL_INTERFACES: &[&str] = &["tailscale0", "wg-*", "tun*", "zt*", "wt*"];

/// What the ruleset should allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallPlan {
    /// The USB link to the host (always reachable).
    pub usb_interface: String,
    /// The user opted in to the dashboard answering on Wi-Fi, Ethernet and tunnels too.
    pub dashboard_on_networks: bool,
    /// `Some` while the kill switch holds: the daemon cgroups that exist right now.
    pub kill_switch: Option<Vec<String>>,
    /// `Some(interface behind the portal)` while a sign-in is open and the proxy runs (its
    /// cgroup exists, or `nft` would refuse the file).
    pub portal: Option<String>,
}

/// Kernel interface names Sidecar will put in a ruleset (anything else is skipped, so a
/// strange name can never change the rules' meaning).
pub fn safe_interface(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl FirewallPlan {
    pub fn render(&self) -> String {
        let mut always = vec!["lo".to_string(), "tailscale0".to_string()];
        if safe_interface(&self.usb_interface) {
            always.insert(1, self.usb_interface.clone());
        }
        let always = always
            .iter()
            .map(|i| format!("\"{i}\""))
            .collect::<Vec<_>>()
            .join(", ");

        let mut out = String::new();
        out.push_str(
            "# Written by sidecar-helper; loaded by sidecar-firewall.service. Do not edit.\n",
        );
        out.push_str("table inet sidecar\ndelete table inet sidecar\ntable inet sidecar {\n");

        out.push_str(
            "  chain input {\n    type filter hook input priority filter; policy accept;\n",
        );
        out.push_str(&format!(
            "    # Rescue page: only on the rescue hotspot's address.\n    \
             ip daddr != {RESCUE_ADDRESS} tcp dport {RESCUE_PAGE_PORT} drop\n    \
             meta nfproto ipv6 tcp dport {RESCUE_PAGE_PORT} drop\n"
        ));
        if self.dashboard_on_networks {
            out.push_str("    # Dashboard: answers on every network (the user opted in).\n");
        } else {
            out.push_str(&format!(
                "    # Dashboard: only on loopback, the USB link and Tailscale.\n    \
                 iifname != {{ {always} }} tcp dport {{ 80, 443 }} drop\n    \
                 iifname != {{ {always} }} udp dport 443 drop\n"
            ));
        }
        if safe_interface(&self.usb_interface) {
            out.push_str(&format!(
                "    # Captive portal sign-in proxy: only over the USB link.\n    \
                 iifname != \"{}\" tcp dport {PROXY_PORT} drop\n",
                self.usb_interface
            ));
        } else {
            out.push_str(&format!("    tcp dport {PROXY_PORT} drop\n"));
        }
        out.push_str("  }\n");

        out.push_str(&format!(
            "  chain rescue_redirect {{\n    type nat hook prerouting priority dstnat; policy accept;\n    \
             ip daddr {RESCUE_ADDRESS} tcp dport 80 redirect to :{RESCUE_PAGE_PORT}\n  }}\n"
        ));

        let portal = self
            .portal
            .as_deref()
            .filter(|i| safe_interface(i) && safe_interface(&self.usb_interface));
        if self.kill_switch.is_some() || portal.is_some() {
            out.push_str(
                "  chain output {\n    type filter hook output priority filter; policy accept;\n",
            );
        }
        if let Some(iface) = portal {
            out.push_str(&format!(
                "    # Captive portal sign-in: the proxy talks to the portal network and the host,\n    \
                 # nothing else (not the Pi's own services, not tunnels).\n    \
                 socket cgroupv2 level 2 \"{PROXY_CGROUP}\" oifname {{ \"{iface}\", \"{}\" }} accept\n    \
                 socket cgroupv2 level 2 \"{PROXY_CGROUP}\" reject\n",
                self.usb_interface
            ));
        }
        if let Some(cgroups) = &self.kill_switch {
            out.push_str(
                "    # Kill switch: a full-tunnel VPN is on; nothing leaves outside a tunnel.\n",
            );
            out.push_str("    oifname \"lo\" accept\n");
            if safe_interface(&self.usb_interface) {
                out.push_str(&format!("    oifname \"{}\" accept\n", self.usb_interface));
            }
            for t in TUNNEL_INTERFACES {
                out.push_str(&format!("    oifname \"{t}\" accept\n"));
            }
            out.push_str(&format!(
                "    meta mark {WIREGUARD_FWMARK:#x} accept\n    \
                 meta mark & 0xff0000 == {TAILSCALE_BYPASS_MARK:#x} accept\n    \
                 meta mark {NETBIRD_FWMARK:#x} accept\n"
            ));
            for c in cgroups {
                if VPN_DAEMON_CGROUPS.contains(&c.as_str()) {
                    out.push_str(&format!("    socket cgroupv2 level 2 \"{c}\" accept\n"));
                }
            }
            out.push_str(
                "    udp sport 68 udp dport 67 accept\n    \
                 udp dport 547 accept\n    \
                 ip6 daddr { fe80::/10, ff02::/16 } accept\n    \
                 # The local network stays reachable, but not its DNS.\n    \
                 udp dport 53 reject\n    \
                 tcp dport 53 reject\n    \
                 ip daddr { 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16 } accept\n    \
                 ip6 daddr fc00::/7 accept\n    \
                 counter reject\n",
            );
        }
        if self.kill_switch.is_some() || portal.is_some() {
            out.push_str("  }\n");
        }
        out.push_str("}\n");
        out
    }
}

/// Which full-tunnel VPNs the user wants on. A VPN joins when it is seen active with a
/// full tunnel, and leaves only when the user turns it off, so a tunnel that drops on its
/// own keeps the kill switch holding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KillSwitch {
    pub armed: BTreeSet<String>,
}

impl KillSwitch {
    pub fn from_lines(text: &str) -> Self {
        KillSwitch {
            armed: text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && l.len() <= 64)
                .map(String::from)
                .collect(),
        }
    }

    pub fn to_lines(&self) -> String {
        self.armed.iter().map(|n| format!("{n}\n")).collect()
    }

    /// Arms for every active full-tunnel VPN. Returns whether anything changed.
    pub fn observe(&mut self, vpn: &[VpnProfileInfo]) -> bool {
        let mut changed = false;
        for p in vpn.iter().filter(|p| p.active && p.full_tunnel) {
            changed |= self.armed.insert(p.name.clone());
        }
        changed
    }

    /// The user turned `name` off (or made it split-tunnel, or deleted it).
    pub fn disarm(&mut self, name: &str) -> bool {
        self.armed.remove(name)
    }

    pub fn holding(&self) -> bool {
        !self.armed.is_empty()
    }

    /// Holding, and none of the armed VPNs is connected: the Pi has no internet.
    pub fn blocking(&self, vpn: &[VpnProfileInfo]) -> bool {
        self.holding()
            && !vpn
                .iter()
                .any(|p| p.active && p.full_tunnel && self.armed.contains(&p.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sidecar_proto::VpnKind;

    fn vpn(name: &str, active: bool, full: bool) -> VpnProfileInfo {
        VpnProfileInfo {
            name: name.into(),
            kind: VpnKind::Wireguard,
            active,
            full_tunnel: full,
            detail: None,
        }
    }

    #[test]
    fn dashboard_closed_by_default() {
        let p = FirewallPlan {
            usb_interface: "usb0".into(),
            dashboard_on_networks: false,
            kill_switch: None,
            portal: None,
        };
        let r = p.render();
        assert!(r.contains(
            "iifname != { \"lo\", \"usb0\", \"tailscale0\" } tcp dport { 80, 443 } drop"
        ));
        assert!(r.contains("udp dport 443 drop"));
        assert!(!r.contains("chain output"));
        assert!(r.starts_with("# Written"));
        assert!(r.contains("delete table inet sidecar\n"));
        // The rescue page answers only on the rescue hotspot, on port 80 there.
        assert!(r.contains("ip daddr != 10.42.99.1 tcp dport 8099 drop"));
        assert!(r.contains("ip daddr 10.42.99.1 tcp dport 80 redirect to :8099"));

        let open = FirewallPlan {
            dashboard_on_networks: true,
            ..p
        }
        .render();
        assert!(!open.contains("dport { 80, 443 } drop"));
    }

    #[test]
    fn kill_switch_rules() {
        let p = FirewallPlan {
            usb_interface: "usb0".into(),
            dashboard_on_networks: false,
            kill_switch: Some(vec![
                "system.slice/NetworkManager.service".into(),
                "system.slice/evil\" accept; #".into(),
            ]),
            portal: None,
        };
        let r = p.render();
        assert!(r.contains("oifname \"usb0\" accept"));
        assert!(r.contains("oifname \"wg-*\" accept"));
        assert!(r.contains("meta mark 0x5c1de accept"));
        assert!(r.contains("socket cgroupv2 level 2 \"system.slice/NetworkManager.service\""));
        assert!(!r.contains("evil"), "only known cgroups");
        let dns = r.find("udp dport 53 reject").unwrap();
        let lan = r.find("192.168.0.0/16").unwrap();
        assert!(dns < lan, "LAN DNS refused before LAN is allowed");
        assert!(r.trim_end().ends_with("counter reject\n  }\n}"));
    }

    #[test]
    fn odd_interface_names_are_left_out() {
        assert!(safe_interface("usb0"));
        assert!(safe_interface("wg-home"));
        assert!(!safe_interface("a\"b"));
        assert!(!safe_interface("averyveryverylongname"));
        let r = FirewallPlan {
            usb_interface: "x\" accept".into(),
            dashboard_on_networks: false,
            kill_switch: Some(vec![]),
            portal: Some("wlan0\" accept".into()),
        }
        .render();
        assert!(!r.contains("x\" accept"));
        assert!(!r.contains("wlan0\" accept"));
    }

    #[test]
    fn portal_sign_in_rules() {
        let base = FirewallPlan {
            usb_interface: "usb0".into(),
            dashboard_on_networks: false,
            kill_switch: None,
            portal: None,
        };
        let r = base.render();
        assert!(r.contains("iifname != \"usb0\" tcp dport 8098 drop"));
        assert!(!r.contains("sidecar-portal"));

        let r = FirewallPlan {
            portal: Some("wlan0".into()),
            ..base.clone()
        }
        .render();
        assert!(r.contains("chain output"));
        assert!(r.contains(
            "socket cgroupv2 level 2 \"system.slice/sidecar-portal.service\" oifname { \"wlan0\", \"usb0\" } accept"
        ));
        assert!(r.contains("\"system.slice/sidecar-portal.service\" reject"));
        assert!(!r.contains("counter reject"), "no kill switch");

        // With the kill switch: the portal exemption comes before the switch's rejects.
        let r = FirewallPlan {
            portal: Some("wlan0".into()),
            kill_switch: Some(vec![]),
            ..base
        }
        .render();
        let exempt = r.find("sidecar-portal.service\" oifname").unwrap();
        assert!(exempt < r.find("udp dport 53 reject").unwrap());
        assert_eq!(r.matches("chain output").count(), 1);
        assert!(r.trim_end().ends_with("counter reject\n  }\n}"));
    }

    #[test]
    fn kill_switch_survives_a_dropped_tunnel() {
        let mut k = KillSwitch::default();
        assert!(
            !k.observe(&[vpn("home", true, false)]),
            "split tunnel doesn't arm"
        );
        assert!(k.observe(&[vpn("home", true, true)]));
        assert!(!k.blocking(&[vpn("home", true, true)]));
        // The tunnel drops on its own: still armed, now blocking.
        assert!(!k.observe(&[vpn("home", false, true)]));
        assert!(k.blocking(&[vpn("home", false, true)]));
        // The user turns it off.
        assert!(k.disarm("home"));
        assert!(!k.holding());

        let k = KillSwitch::from_lines("home\n\ntailscale\n");
        assert_eq!(k.to_lines(), "home\ntailscale\n");
    }
}
