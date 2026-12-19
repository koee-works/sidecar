//! A stable dashboard address across the USB link's two modes.
//!
//! `rpi-usb-gadget` runs the USB link (`usb0`) in one of two NetworkManager profiles:
//!
//! - **shared**: the Pi is `10.12.194.1/28` and serves DHCP and DNS to the host.
//! - **client**: the host shares its internet (Windows ICS, macOS Internet Sharing, Linux NM
//!   "shared") and the Pi takes whatever address the host's DHCP hands out.
//!
//! The browser should not have to care. Sidecar's answer:
//!
//! 1. The **hostname** is the identity. The TLS certificate and the sign-in cookie are tied to
//!    the name, not the address, so the name must resolve correctly in both modes.
//! 2. In client mode the Pi adds a **fixed alias** in the host's sharing subnet (`.250`, e.g.
//!    `192.168.137.250` under Windows ICS). Only the host and the Pi live on that cable, so no
//!    one else can hold the address, and it stays the same every time the same host shares.
//!    The DHCP lease alone would change from plug to plug.
//! 3. The name points at the current address: the Pi's own dnsmasq answers it in shared mode,
//!    and a public DNS record (updated by the Pi whenever it is online and the address
//!    changed) covers client mode, where the host asks its own DNS server.
//! 4. `http://10.12.194.1/` and `<hostname>.local` (mDNS) stay as fallbacks.

use std::net::Ipv4Addr;

use sidecar_proto::{HostSharing, UsbMode};

use crate::cidr::Cidr;

/// rpi-usb-gadget's default shared-mode address.
pub const SHARED_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 12, 194, 1);
pub const SHARED_PREFIX: u8 = 28;
/// Host part of the alias added in client mode.
pub const ALIAS_HOST_OCTET: u8 = 250;

/// What `usb0` looks like right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsbObservation {
    pub interface: String,
    /// Link up with a host on the other end.
    pub carrier: bool,
    /// IPv4 addresses with prefix, as NetworkManager reports them.
    pub addresses: Vec<(Ipv4Addr, u8)>,
    /// Default gateway on this interface, if any (client mode only).
    pub gateway: Option<Ipv4Addr>,
    /// The NM profile currently active on it, if known: "shared" or "client" method.
    pub shared_method: Option<bool>,
}

/// What should be done about addressing, derived from the observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressPlan {
    pub mode: UsbMode,
    /// The address the dashboard name should resolve to.
    pub dashboard: Option<Ipv4Addr>,
    /// An alias the helper must add to the interface (client mode), with its prefix.
    pub add_alias: Option<(Ipv4Addr, u8)>,
    /// The value for NetworkManager's shared dnsmasq (`address=/name/ip`), shared mode only.
    pub local_dns: Option<Ipv4Addr>,
    /// The public A record to publish once a domain exists.
    pub public_record: Option<Ipv4Addr>,
}

pub fn classify_host(gateway: Ipv4Addr) -> HostSharing {
    let o = gateway.octets();
    match o {
        [192, 168, 137, 1] => HostSharing::WindowsIcs,
        [192, 168, 2, 1] => HostSharing::MacInternetSharing,
        [10, 42, _, 1] => HostSharing::LinuxShared,
        _ => HostSharing::Unknown,
    }
}

fn is_shared_address(a: Ipv4Addr, prefix: u8) -> bool {
    a == SHARED_ADDRESS && prefix == SHARED_PREFIX
}

/// Picks the alias for client mode: `.250` in the lease's subnet, or the nearest free
/// address below it when that clashes with the gateway or the lease, or when the subnet is
/// smaller than a /24.
pub fn stable_alias(lease: Ipv4Addr, prefix: u8, gateway: Ipv4Addr) -> Option<Ipv4Addr> {
    if !(8..=30).contains(&prefix) {
        return None;
    }
    let net = Cidr::new(lease.into(), prefix)?;
    let base = u32::from(lease) & (u32::MAX << (32 - prefix));
    let broadcast = base | !(u32::MAX << (32 - prefix));
    let preferred = (u32::from(lease) & 0xffff_ff00) | ALIAS_HOST_OCTET as u32;
    let start = if net.contains(Ipv4Addr::from(preferred).into()) && preferred < broadcast {
        preferred
    } else {
        broadcast - 1
    };
    (base + 1..=start)
        .rev()
        .map(Ipv4Addr::from)
        .find(|&a| a != gateway && a != lease)
}

pub fn plan(obs: &UsbObservation) -> AddressPlan {
    let none = AddressPlan {
        mode: UsbMode::Down,
        dashboard: None,
        add_alias: None,
        local_dns: None,
        public_record: None,
    };
    if !obs.carrier || obs.addresses.is_empty() {
        return none;
    }

    let shared = obs
        .addresses
        .iter()
        .find(|(a, p)| is_shared_address(*a, *p));
    let client_gateway = obs.gateway.filter(|_| obs.shared_method != Some(true));

    if let (Some(gw), false) = (client_gateway, shared.is_some() && obs.gateway.is_none()) {
        // Client mode: the lease is the address in the gateway's subnet that isn't our alias.
        let lease = obs.addresses.iter().find(|(a, p)| {
            Cidr::new((*a).into(), *p).is_some_and(|c| c.contains(gw.into()))
                && a.octets()[3] != ALIAS_HOST_OCTET
        });
        let lease = lease.or_else(|| {
            obs.addresses
                .iter()
                .find(|(a, p)| Cidr::new((*a).into(), *p).is_some_and(|c| c.contains(gw.into())))
        });
        if let Some(&(lease, prefix)) = lease {
            let alias = stable_alias(lease, prefix, gw);
            let present = alias.is_some_and(|al| obs.addresses.iter().any(|(a, _)| *a == al));
            let dashboard = alias.or(Some(lease));
            return AddressPlan {
                mode: UsbMode::Client {
                    lease: format!("{lease}/{prefix}"),
                    gateway: gw.to_string(),
                    host: classify_host(gw),
                },
                dashboard,
                add_alias: alias.filter(|_| !present).map(|a| (a, prefix)),
                local_dns: None,
                public_record: dashboard,
            };
        }
    }

    if let Some(&(a, _)) = shared {
        return AddressPlan {
            mode: UsbMode::Shared {
                address: a.to_string(),
            },
            dashboard: Some(a),
            add_alias: None,
            local_dns: Some(a),
            public_record: Some(a),
        };
    }

    // Some other static setup (a customised shared subnet): use the first address.
    let (a, _) = obs.addresses[0];
    AddressPlan {
        mode: UsbMode::Shared {
            address: a.to_string(),
        },
        dashboard: Some(a),
        add_alias: None,
        local_dns: Some(a),
        public_record: Some(a),
    }
}

/// The line for `/etc/NetworkManager/dnsmasq-shared.d/sidecar.conf`.
/// The USB link's shared profile must not advertise IPv6 routes to the host. Returns the
/// IPv6 method to switch to, if it needs changing.
pub fn usb_ipv6_fix(interface: &str, ipv4_method: &str, ipv6_method: &str) -> Option<&'static str> {
    (interface == "usb0" && ipv4_method == "shared" && ipv6_method == "shared")
        .then_some("link-local")
}

/// dnsmasq options for NetworkManager's shared mode on the USB link
/// (`/etc/NetworkManager/dnsmasq-shared.d/`): hand the host an address, but no default
/// route and no DNS server, so its own internet and name lookups stay its own.
pub const DNSMASQ_NO_ROUTE_NO_DNS: &str = "dhcp-option=3\ndhcp-option=6\n";

pub fn dnsmasq_line(domain: &str, addr: Ipv4Addr) -> String {
    format!("address=/{domain}/{addr}\n")
}

/// Decides whether the public record needs updating. Only when online, only when changed,
/// and never to a "down" state (keep the last good answer rather than publish nothing).
pub fn public_record_update(
    plan: &AddressPlan,
    last_published: Option<Ipv4Addr>,
    online: bool,
) -> Option<Ipv4Addr> {
    let want = plan.public_record?;
    (online && last_published != Some(want)).then_some(want)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    fn obs(addrs: &[(&str, u8)], gw: Option<&str>) -> UsbObservation {
        UsbObservation {
            interface: "usb0".into(),
            carrier: true,
            addresses: addrs.iter().map(|(a, p)| (ip(a), *p)).collect(),
            gateway: gw.map(ip),
            shared_method: None,
        }
    }

    #[test]
    fn usb_never_routes_the_host() {
        assert_eq!(usb_ipv6_fix("usb0", "shared", "shared"), Some("link-local"));
        assert_eq!(usb_ipv6_fix("usb0", "shared", "link-local"), None);
        assert_eq!(usb_ipv6_fix("usb0", "auto", "shared"), None);
        assert_eq!(usb_ipv6_fix("wlan0", "shared", "shared"), None);
        assert_eq!(DNSMASQ_NO_ROUTE_NO_DNS.lines().count(), 2);
    }

    #[test]
    fn shared_mode() {
        let p = plan(&obs(&[("10.12.194.1", 28)], None));
        assert_eq!(
            p.mode,
            UsbMode::Shared {
                address: "10.12.194.1".into()
            }
        );
        assert_eq!(p.dashboard, Some(SHARED_ADDRESS));
        assert_eq!(p.local_dns, Some(SHARED_ADDRESS));
        assert_eq!(p.add_alias, None);
    }

    #[test]
    fn windows_ics_gets_fixed_alias() {
        let p = plan(&obs(&[("192.168.137.83", 24)], Some("192.168.137.1")));
        assert!(matches!(
            p.mode,
            UsbMode::Client {
                host: HostSharing::WindowsIcs,
                ..
            }
        ));
        assert_eq!(p.dashboard, Some(ip("192.168.137.250")));
        assert_eq!(p.add_alias, Some((ip("192.168.137.250"), 24)));
        assert_eq!(p.public_record, Some(ip("192.168.137.250")));
        assert_eq!(p.local_dns, None);

        // Once the alias is on the interface it isn't added again, and it isn't mistaken
        // for the lease.
        let p = plan(&obs(
            &[("192.168.137.250", 24), ("192.168.137.83", 24)],
            Some("192.168.137.1"),
        ));
        assert_eq!(p.add_alias, None);
        assert_eq!(p.dashboard, Some(ip("192.168.137.250")));
        assert!(
            matches!(p.mode, UsbMode::Client { ref lease, .. } if lease == "192.168.137.83/24")
        );
    }

    #[test]
    fn same_host_same_address_across_leases() {
        let a = plan(&obs(&[("192.168.2.3", 24)], Some("192.168.2.1")));
        let b = plan(&obs(&[("192.168.2.17", 24)], Some("192.168.2.1")));
        assert_eq!(a.dashboard, b.dashboard);
        assert!(matches!(
            a.mode,
            UsbMode::Client {
                host: HostSharing::MacInternetSharing,
                ..
            }
        ));
    }

    #[test]
    fn alias_avoids_clashes_and_small_subnets() {
        // Lease is .250 itself.
        assert_eq!(
            stable_alias(ip("192.168.137.250"), 24, ip("192.168.137.1")),
            Some(ip("192.168.137.249"))
        );
        // A /28 can't hold .250: use the top usable address.
        assert_eq!(
            stable_alias(ip("10.0.0.2"), 28, ip("10.0.0.1")),
            Some(ip("10.0.0.14"))
        );
        // A /30 holds only the host and the Pi: no room for an alias.
        assert_eq!(stable_alias(ip("10.0.0.1"), 30, ip("10.0.0.2")), None);
        assert_eq!(stable_alias(ip("10.0.0.1"), 31, ip("10.0.0.0")), None);
    }

    #[test]
    fn linux_host_sharing() {
        let p = plan(&obs(&[("10.42.0.57", 24)], Some("10.42.0.1")));
        assert_eq!(p.dashboard, Some(ip("10.42.0.250")));
    }

    #[test]
    fn down_when_no_carrier() {
        let mut o = obs(&[("10.12.194.1", 28)], None);
        o.carrier = false;
        assert_eq!(plan(&o).mode, UsbMode::Down);
        assert_eq!(plan(&o).dashboard, None);
    }

    #[test]
    fn public_record_only_when_online_and_changed() {
        let p = plan(&obs(&[("192.168.137.83", 24)], Some("192.168.137.1")));
        let want = ip("192.168.137.250");
        assert_eq!(public_record_update(&p, None, true), Some(want));
        assert_eq!(public_record_update(&p, Some(want), true), None);
        assert_eq!(public_record_update(&p, None, false), None);
        let down = plan(&UsbObservation::default());
        assert_eq!(public_record_update(&down, Some(want), true), None);
    }

    #[test]
    fn dnsmasq() {
        assert_eq!(
            dnsmasq_line("sidecar.example.net", SHARED_ADDRESS),
            "address=/sidecar.example.net/10.12.194.1\n"
        );
    }
}
