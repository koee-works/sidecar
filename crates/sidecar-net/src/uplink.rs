//! Choosing the internet uplink.
//!
//! The fallback chain, best first: Ethernet, a known Wi-Fi network, the host sharing its
//! internet over the USB cable, a phone hotspot. When none works for a while, the dashboard
//! (always reachable over USB) offers Wi-Fi setup.
//!
//! NetworkManager keeps every available link up; Sidecar steers traffic by giving each link a
//! route metric (lower wins) and reapplying it, which doesn't drop connections. The
//! [`Supervisor`] adds hysteresis so a link that comes and goes doesn't make traffic flap:
//! a better link must stay healthy for `promote_after` before it takes over, and the current
//! one must fail for `demote_after` before it is dropped (at once if it loses carrier).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use sidecar_proto::{Connectivity, UplinkKind, UplinkState};

/// NetworkManager device types (NMDeviceType).
pub const NM_DEVICE_ETHERNET: u32 = 1;
pub const NM_DEVICE_WIFI: u32 = 2;
/// A phone sharing its internet over Bluetooth (PAN).
pub const NM_DEVICE_BT: u32 = 5;

/// NetworkManager metered values (NMMetered).
pub const NM_METERED_YES: u32 = 1;
pub const NM_METERED_GUESS_YES: u32 = 3;

/// What is known about one link, from NetworkManager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkObservation {
    pub kind: UplinkKind,
    pub interface: String,
    pub name: Option<String>,
    pub carrier: bool,
    /// Has an IPv4 or IPv6 default route.
    pub has_default_route: bool,
    pub connectivity: Connectivity,
}

impl LinkObservation {
    /// Usable right now. `Unknown` connectivity counts when there is a default route, because
    /// NetworkManager's connectivity check may be turned off.
    pub fn healthy(&self) -> bool {
        self.carrier
            && self.has_default_route
            && matches!(
                self.connectivity,
                Connectivity::Full | Connectivity::Unknown
            )
    }
}

/// Facts about an NM device, enough to classify it.
#[derive(Debug, Clone, Default)]
pub struct DeviceFacts<'a> {
    pub device_type: u32,
    pub interface: &'a str,
    /// Kernel driver, such as `rndis_host` or `cdc_ether` for a USB-tethered phone.
    pub driver: &'a str,
    pub metered: u32,
    /// The interface is Sidecar's own USB gadget link to the host (`usb0`).
    pub is_gadget: bool,
    /// The SSID is on the user's list of phone hotspots.
    pub user_marked_hotspot: bool,
}

/// Maps an NM device to an uplink kind, or `None` for devices that aren't uplinks
/// (loopback, bridges, VPN tunnels, the gadget link in shared mode is still classified and
/// the caller ignores it when it has no default route).
pub fn classify(d: &DeviceFacts<'_>) -> Option<UplinkKind> {
    // usb0 is a bridge (rpi-usb-gadget) or a plain NCM/ECM device: check it first.
    if d.is_gadget {
        return Some(UplinkKind::HostShared);
    }
    // The gadget's own function netdevs, enslaved to the usb0 bridge.
    if d.driver == "g_ether" || is_gadget_port(d.interface) {
        return None;
    }
    let metered = d.metered == NM_METERED_YES || d.metered == NM_METERED_GUESS_YES;
    match d.device_type {
        NM_DEVICE_WIFI if metered || d.user_marked_hotspot => Some(UplinkKind::PhoneHotspot),
        NM_DEVICE_WIFI => Some(UplinkKind::KnownWifi),
        NM_DEVICE_ETHERNET
            if matches!(d.driver, "rndis_host" | "cdc_ether" | "cdc_ncm" | "ipheth") =>
        {
            Some(UplinkKind::PhoneHotspot)
        }
        NM_DEVICE_ETHERNET => Some(UplinkKind::Ethernet),
        NM_DEVICE_BT => Some(UplinkKind::PhoneHotspot),
        _ => None,
    }
}

/// rpi-usb-gadget names the function netdevs under its bridge `usbrndis0`, `usbecm0`, ...
fn is_gadget_port(iface: &str) -> bool {
    ["usbrndis", "usbecm", "usbncm"]
        .iter()
        .any(|p| iface.starts_with(p))
}

#[derive(Debug, Clone)]
pub struct Policy {
    /// Preference order, best first. Kinds left out are never used.
    pub order: Vec<UplinkKind>,
    pub promote_after: Duration,
    pub demote_after: Duration,
    /// No healthy uplink for this long: ask for setup.
    pub setup_after: Duration,
    /// Route metric of the active uplink; the others get +100 per rank.
    pub base_metric: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            order: vec![
                UplinkKind::Ethernet,
                UplinkKind::KnownWifi,
                UplinkKind::HostShared,
                UplinkKind::PhoneHotspot,
            ],
            promote_after: Duration::from_secs(10),
            demote_after: Duration::from_secs(15),
            setup_after: Duration::from_secs(30),
            base_metric: 100,
        }
    }
}

impl Policy {
    fn rank(&self, kind: UplinkKind) -> Option<usize> {
        self.order.iter().position(|k| *k == kind)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub uplinks: Vec<UplinkState>,
    pub active: Option<String>,
    pub setup_needed: bool,
    pub captive_portal: Option<String>,
    /// Interfaces whose route metric must change: (interface, new metric).
    pub metric_changes: Vec<(String, u32)>,
}

#[derive(Debug)]
struct Track {
    healthy_since: Option<Instant>,
    unhealthy_since: Option<Instant>,
}

#[derive(Debug)]
pub struct Supervisor {
    policy: Policy,
    tracks: HashMap<String, Track>,
    active: Option<String>,
    no_uplink_since: Option<Instant>,
    applied_metrics: HashMap<String, u32>,
}

impl Supervisor {
    pub fn new(policy: Policy, now: Instant) -> Self {
        Supervisor {
            policy,
            tracks: HashMap::new(),
            active: None,
            no_uplink_since: Some(now),
            applied_metrics: HashMap::new(),
        }
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Feeds one round of observations and returns what to do.
    pub fn evaluate(&mut self, now: Instant, links: &[LinkObservation]) -> Decision {
        // Track how long each link has been (un)healthy.
        self.tracks
            .retain(|iface, _| links.iter().any(|l| &l.interface == iface));
        for l in links {
            let t = self.tracks.entry(l.interface.clone()).or_insert(Track {
                healthy_since: None,
                unhealthy_since: None,
            });
            if l.healthy() {
                t.healthy_since.get_or_insert(now);
                t.unhealthy_since = None;
            } else {
                t.unhealthy_since.get_or_insert(now);
                t.healthy_since = None;
            }
        }

        let rank_of = |l: &LinkObservation| self.policy.rank(l.kind);
        let mut candidates: Vec<&LinkObservation> =
            links.iter().filter(|l| rank_of(l).is_some()).collect();
        // Best first: by policy rank, then interface name for a stable order.
        candidates.sort_by_key(|l| (rank_of(l), l.interface.clone()));

        // Keep the current uplink unless it failed for long enough (or lost carrier).
        let current = self
            .active
            .as_ref()
            .and_then(|a| candidates.iter().find(|l| &l.interface == a).copied());
        let keep_current = current.is_some_and(|c| {
            let t = &self.tracks[&c.interface];
            c.carrier
                && t.unhealthy_since
                    .is_none_or(|since| now.duration_since(since) < self.policy.demote_after)
        });

        let stable = |l: &LinkObservation, tracks: &HashMap<String, Track>| {
            tracks[&l.interface]
                .healthy_since
                .is_some_and(|s| now.duration_since(s) >= self.policy.promote_after)
        };

        let new_active = if keep_current {
            let cur = current.unwrap();
            // Switch only to a better-ranked link that has been healthy long enough.
            candidates
                .iter()
                .take_while(|l| l.interface != cur.interface)
                .find(|l| stable(l, &self.tracks))
                .map(|l| l.interface.clone())
                .or_else(|| Some(cur.interface.clone()))
        } else {
            // Nothing to hold on to: take the best healthy link straight away (waiting would
            // only prolong an outage), preferring one that is already stable.
            candidates
                .iter()
                .find(|l| l.healthy() && stable(l, &self.tracks))
                .or_else(|| candidates.iter().find(|l| l.healthy()))
                .map(|l| l.interface.clone())
        };
        self.active = new_active;

        let any_healthy = candidates.iter().any(|l| l.healthy());
        if any_healthy {
            self.no_uplink_since = None;
        } else {
            self.no_uplink_since.get_or_insert(now);
        }
        let setup_needed = self
            .no_uplink_since
            .is_some_and(|s| now.duration_since(s) >= self.policy.setup_after);

        // Metrics: active gets the base; the rest by rank.
        let mut uplinks = Vec::new();
        let mut metric_changes = Vec::new();
        let mut next = 1;
        for l in &candidates {
            let is_active = self.active.as_deref() == Some(l.interface.as_str());
            let metric = if is_active {
                self.policy.base_metric
            } else {
                let m = self.policy.base_metric + 100 * next;
                next += 1;
                m
            };
            if self.applied_metrics.get(&l.interface) != Some(&metric) {
                metric_changes.push((l.interface.clone(), metric));
                self.applied_metrics.insert(l.interface.clone(), metric);
            }
            uplinks.push(UplinkState {
                kind: l.kind,
                interface: l.interface.clone(),
                name: l.name.clone(),
                connectivity: l.connectivity,
                healthy: l.healthy(),
                active: is_active,
                route_metric: metric,
            });
        }
        self.applied_metrics
            .retain(|iface, _| candidates.iter().any(|l| &l.interface == iface));

        let captive_portal = candidates
            .iter()
            .find(|l| l.connectivity == Connectivity::Portal)
            .map(|l| l.interface.clone());

        Decision {
            uplinks,
            active: self.active.clone(),
            setup_needed,
            captive_portal,
            metric_changes,
        }
    }

    /// Forget applied metrics, e.g. after NetworkManager restarted, so they're reapplied.
    pub fn reset_metrics(&mut self) {
        self.applied_metrics.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(kind: UplinkKind, iface: &str, healthy: bool) -> LinkObservation {
        LinkObservation {
            kind,
            interface: iface.into(),
            name: None,
            carrier: true,
            has_default_route: healthy,
            connectivity: if healthy {
                Connectivity::Full
            } else {
                Connectivity::None
            },
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn classification() {
        let wifi = DeviceFacts {
            device_type: NM_DEVICE_WIFI,
            interface: "wlan0",
            ..Default::default()
        };
        assert_eq!(classify(&wifi), Some(UplinkKind::KnownWifi));
        let hotspot = DeviceFacts {
            metered: NM_METERED_GUESS_YES,
            ..wifi.clone()
        };
        assert_eq!(classify(&hotspot), Some(UplinkKind::PhoneHotspot));
        let marked = DeviceFacts {
            user_marked_hotspot: true,
            ..wifi.clone()
        };
        assert_eq!(classify(&marked), Some(UplinkKind::PhoneHotspot));
        let eth = DeviceFacts {
            device_type: NM_DEVICE_ETHERNET,
            interface: "eth0",
            driver: "bcmgenet",
            ..Default::default()
        };
        assert_eq!(classify(&eth), Some(UplinkKind::Ethernet));
        let gadget = DeviceFacts {
            device_type: 13, // bridge
            interface: "usb0",
            driver: "bridge",
            is_gadget: true,
            ..eth.clone()
        };
        assert_eq!(classify(&gadget), Some(UplinkKind::HostShared));
        let port = DeviceFacts {
            interface: "usbrndis0",
            driver: "g_ether",
            ..eth.clone()
        };
        assert_eq!(classify(&port), None);
        let tether = DeviceFacts {
            interface: "usb1",
            driver: "rndis_host",
            ..eth.clone()
        };
        assert_eq!(classify(&tether), Some(UplinkKind::PhoneHotspot));
        let bt_pan = DeviceFacts {
            device_type: NM_DEVICE_BT,
            interface: "AA:BB:CC:DD:EE:FF",
            ..Default::default()
        };
        assert_eq!(classify(&bt_pan), Some(UplinkKind::PhoneHotspot));
        let other = DeviceFacts {
            device_type: 14,
            ..Default::default()
        };
        assert_eq!(classify(&other), None);
    }

    #[test]
    fn picks_best_healthy_immediately_at_start() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(Policy::default(), t0);
        let d = s.evaluate(
            t0,
            &[
                link(UplinkKind::HostShared, "usb0", true),
                link(UplinkKind::KnownWifi, "wlan0", true),
            ],
        );
        assert_eq!(d.active.as_deref(), Some("wlan0"));
        assert!(!d.setup_needed);
        let m: HashMap<_, _> = d.metric_changes.into_iter().collect();
        assert_eq!(m["wlan0"], 100);
        assert_eq!(m["usb0"], 200);
    }

    #[test]
    fn better_link_must_be_stable_before_taking_over() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(Policy::default(), t0);
        let usb = link(UplinkKind::HostShared, "usb0", true);
        s.evaluate(t0, std::slice::from_ref(&usb));
        // Wi-Fi appears: not yet.
        let wifi = link(UplinkKind::KnownWifi, "wlan0", true);
        let d = s.evaluate(t0 + secs(1), &[usb.clone(), wifi.clone()]);
        assert_eq!(d.active.as_deref(), Some("usb0"));
        let d = s.evaluate(t0 + secs(5), &[usb.clone(), wifi.clone()]);
        assert_eq!(d.active.as_deref(), Some("usb0"));
        assert!(d.metric_changes.is_empty());
        // Wi-Fi blips: the clock restarts.
        let mut down = wifi.clone();
        down.has_default_route = false;
        s.evaluate(t0 + secs(8), &[usb.clone(), down]);
        let d = s.evaluate(t0 + secs(12), &[usb.clone(), wifi.clone()]);
        assert_eq!(d.active.as_deref(), Some("usb0"));
        let d = s.evaluate(t0 + secs(22), &[usb.clone(), wifi.clone()]);
        assert_eq!(d.active.as_deref(), Some("wlan0"));
        let m: HashMap<_, _> = d.metric_changes.into_iter().collect();
        assert_eq!(m.get("wlan0"), Some(&100));
        assert_eq!(m.get("usb0"), Some(&200));
    }

    #[test]
    fn current_link_survives_short_failure_but_not_carrier_loss() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(Policy::default(), t0);
        let wifi = link(UplinkKind::KnownWifi, "wlan0", true);
        let phone = link(UplinkKind::PhoneHotspot, "usb1", true);
        s.evaluate(t0, &[wifi.clone(), phone.clone()]);
        let mut sick = wifi.clone();
        sick.connectivity = Connectivity::Limited;
        let d = s.evaluate(t0 + secs(1), &[sick.clone(), phone.clone()]);
        assert_eq!(d.active.as_deref(), Some("wlan0"));
        let d = s.evaluate(t0 + secs(17), &[sick.clone(), phone.clone()]);
        assert_eq!(d.active.as_deref(), Some("usb1"));

        // Carrier loss drops it at once.
        let mut s = Supervisor::new(Policy::default(), t0);
        s.evaluate(t0, &[wifi.clone(), phone.clone()]);
        let mut gone = wifi.clone();
        gone.carrier = false;
        let d = s.evaluate(t0 + secs(1), &[gone, phone.clone()]);
        assert_eq!(d.active.as_deref(), Some("usb1"));
    }

    #[test]
    fn setup_needed_after_a_while_without_uplink() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(Policy::default(), t0);
        let usb = link(UplinkKind::HostShared, "usb0", false);
        let d = s.evaluate(t0 + secs(5), std::slice::from_ref(&usb));
        assert!(!d.setup_needed);
        assert_eq!(d.active, None);
        let d = s.evaluate(t0 + secs(31), std::slice::from_ref(&usb));
        assert!(d.setup_needed);
        let d = s.evaluate(t0 + secs(32), &[link(UplinkKind::KnownWifi, "wlan0", true)]);
        assert!(!d.setup_needed);
        assert_eq!(d.active.as_deref(), Some("wlan0"));
    }

    #[test]
    fn captive_portal_is_reported_and_not_used() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(Policy::default(), t0);
        let mut hotel = link(UplinkKind::KnownWifi, "wlan0", true);
        hotel.connectivity = Connectivity::Portal;
        let d = s.evaluate(t0, &[hotel, link(UplinkKind::HostShared, "usb0", true)]);
        assert_eq!(d.captive_portal.as_deref(), Some("wlan0"));
        assert_eq!(d.active.as_deref(), Some("usb0"));
    }

    #[test]
    fn user_order_and_exclusions() {
        let t0 = Instant::now();
        let policy = Policy {
            order: vec![UplinkKind::HostShared, UplinkKind::KnownWifi],
            ..Policy::default()
        };
        let mut s = Supervisor::new(policy, t0);
        let d = s.evaluate(
            t0,
            &[
                link(UplinkKind::KnownWifi, "wlan0", true),
                link(UplinkKind::HostShared, "usb0", true),
                link(UplinkKind::PhoneHotspot, "usb1", true),
            ],
        );
        assert_eq!(d.active.as_deref(), Some("usb0"));
        assert!(d.uplinks.iter().all(|u| u.interface != "usb1"));
    }
}
