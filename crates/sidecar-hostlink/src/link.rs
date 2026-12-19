//! State of the USB link to the host, read without privileges.
//!
//! Sources, all world-readable on Raspberry Pi OS:
//! - `/sys/class/udc/<udc>/state`: the USB device controller. `configured` means the host
//!   enumerated the gadget and picked a configuration, so a driver bound on the host side.
//!   `not attached` means no cable or no data lines; `default`/`addressed` that the host saw
//!   the device but no driver took it (on Windows: the yellow "unknown device" case).
//! - `/sys/class/net/<iface>/{operstate,carrier}`: the network interface the gadget created.
//! - The interface's IPv4 addresses (getifaddrs).
//! - NetworkManager's dnsmasq lease file for the interface, present in SHARED mode, which
//!   names the host computer and its address.
//!
//! Which address the host should use, and whether the Pi is in SHARED or CLIENT mode, belongs
//! to the networking layer (the helper's `network_status` action). This module only answers
//! "is a host plugged in, and did its driver bind?".

use std::path::{Path, PathBuf};

use serde::Serialize;

/// Where to read from. Tests and `--mock` point these at a fixture tree.
#[derive(Debug, Clone)]
pub struct LinkSources {
    pub sysfs: PathBuf,
    pub interface: String,
    pub lease_file: PathBuf,
    /// Read addresses with getifaddrs. Off in tests, which supply none.
    pub read_addresses: bool,
}

impl Default for LinkSources {
    fn default() -> Self {
        Self::for_interface("usb0")
    }
}

impl LinkSources {
    pub fn for_interface(iface: &str) -> Self {
        LinkSources {
            sysfs: "/sys".into(),
            interface: iface.to_string(),
            lease_file: format!("/var/lib/NetworkManager/dnsmasq-{iface}.leases").into(),
            read_addresses: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostState {
    /// No USB device controller: gadget mode isn't enabled on this Pi.
    NoGadget,
    /// The controller exists but nothing is attached (cable unplugged or power-only cable).
    Unplugged,
    /// The host sees the device but no driver bound to it.
    NoDriver,
    /// A host driver bound and the network interface has carrier.
    Connected,
    /// A host driver bound but the interface is down or missing.
    LinkDown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Udc {
    pub name: String,
    pub state: String,
    pub speed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostLease {
    pub ip: String,
    pub mac: String,
    /// The host computer's name, as it sent it in DHCP. `None` when it sent none.
    pub hostname: Option<String>,
    pub expires_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkStatus {
    pub state: HostState,
    pub interface: String,
    pub udc: Option<Udc>,
    pub operstate: Option<String>,
    pub carrier: Option<bool>,
    /// The Pi's own IPv4 addresses on the USB interface.
    pub ipv4: Vec<String>,
    pub host_leases: Vec<HostLease>,
    /// Plain-language summary for the page.
    pub summary: String,
}

fn read_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

fn first_udc(sysfs: &Path) -> Option<Udc> {
    let dir = sysfs.join("class/udc");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let name = names.into_iter().next()?;
    let base = dir.join(&name);
    Some(Udc {
        state: read_trim(&base.join("state")).unwrap_or_else(|| "unknown".into()),
        speed: read_trim(&base.join("current_speed")).filter(|s| s != "UNKNOWN"),
        name,
    })
}

/// Parse dnsmasq's lease file: `expiry mac ip hostname client-id` per line, `*` for none.
pub fn parse_leases(text: &str) -> Vec<HostLease> {
    text.lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let expires_unix = f.next()?.parse().ok()?;
            let mac = f.next()?.to_string();
            let ip = f.next()?.to_string();
            let hostname = f.next().filter(|h| *h != "*").map(str::to_string);
            ip.parse::<std::net::Ipv4Addr>().ok()?;
            Some(HostLease {
                ip,
                mac,
                hostname,
                expires_unix,
            })
        })
        .collect()
}

pub fn ipv4_of(iface: &str) -> Vec<String> {
    let Ok(addrs) = nix::ifaddrs::getifaddrs() else {
        return Vec::new();
    };
    addrs
        .filter(|a| a.interface_name == iface)
        .filter_map(|a| a.address?.as_sockaddr_in().map(|s| s.ip().to_string()))
        .collect()
}

pub fn read_status(src: &LinkSources) -> LinkStatus {
    let udc = first_udc(&src.sysfs);
    let net = src.sysfs.join("class/net").join(&src.interface);
    let operstate = read_trim(&net.join("operstate"));
    // Reading `carrier` fails with EINVAL while the interface is administratively down.
    let carrier = read_trim(&net.join("carrier")).map(|c| c == "1");
    let ipv4 = if src.read_addresses {
        ipv4_of(&src.interface)
    } else {
        Vec::new()
    };
    let host_leases = std::fs::read_to_string(&src.lease_file)
        .map(|t| parse_leases(&t))
        .unwrap_or_default();

    let state = match &udc {
        None => HostState::NoGadget,
        Some(u) if u.state == "not attached" => HostState::Unplugged,
        Some(u) if u.state != "configured" => HostState::NoDriver,
        Some(_) if carrier == Some(true) => HostState::Connected,
        Some(_) => HostState::LinkDown,
    };
    let summary = match state {
        HostState::NoGadget => "USB gadget mode is not enabled on this Sidecar.".to_string(),
        HostState::Unplugged => {
            "No computer is attached over USB. Check that the cable carries data, not just power."
                .to_string()
        }
        HostState::NoDriver => {
            "The computer sees Sidecar but has not loaded a network driver for it.".to_string()
        }
        HostState::LinkDown => {
            "The computer loaded a driver but the network link is down.".to_string()
        }
        HostState::Connected => match host_leases.iter().find_map(|l| l.hostname.as_deref()) {
            Some(h) => format!("Connected to {h} over USB."),
            None => "Connected over USB.".to_string(),
        },
    };
    LinkStatus {
        state,
        interface: src.interface.clone(),
        udc,
        operstate,
        carrier,
        ipv4,
        host_leases,
        summary,
    }
}

/// Write a fake sysfs tree, for `--mock` runs and tests.
pub fn write_fixture(root: &Path, udc_state: &str, carrier: bool) -> std::io::Result<LinkSources> {
    let udc = root.join("sys/class/udc/fe980000.usb");
    std::fs::create_dir_all(&udc)?;
    std::fs::write(udc.join("state"), format!("{udc_state}\n"))?;
    std::fs::write(udc.join("current_speed"), "high-speed\n")?;
    let net = root.join("sys/class/net/usb0");
    std::fs::create_dir_all(&net)?;
    std::fs::write(
        net.join("operstate"),
        if carrier { "up\n" } else { "down\n" },
    )?;
    std::fs::write(net.join("carrier"), if carrier { "1\n" } else { "0\n" })?;
    let leases = root.join("dnsmasq-usb0.leases");
    std::fs::write(
        &leases,
        "1766130000 0a:1b:2c:3d:4e:5f 10.12.194.7 HOST-LAPTOP 01:0a:1b:2c:3d:4e:5f\n",
    )?;
    Ok(LinkSources {
        sysfs: root.join("sys"),
        interface: "usb0".into(),
        lease_file: leases,
        read_addresses: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_names_the_host() {
        let tmp = tempfile::tempdir().unwrap();
        let src = write_fixture(tmp.path(), "configured", true).unwrap();
        let s = read_status(&src);
        assert_eq!(s.state, HostState::Connected);
        assert_eq!(s.summary, "Connected to HOST-LAPTOP over USB.");
        assert_eq!(s.udc.unwrap().speed.as_deref(), Some("high-speed"));
        assert_eq!(s.host_leases[0].ip, "10.12.194.7");
    }

    #[test]
    fn states_follow_the_controller() {
        let tmp = tempfile::tempdir().unwrap();
        for (udc, carrier, want) in [
            ("not attached", false, HostState::Unplugged),
            ("default", false, HostState::NoDriver),
            ("addressed", false, HostState::NoDriver),
            ("configured", false, HostState::LinkDown),
        ] {
            let src = write_fixture(tmp.path(), udc, carrier).unwrap();
            assert_eq!(read_status(&src).state, want, "{udc}");
        }
    }

    #[test]
    fn no_controller_means_no_gadget() {
        let tmp = tempfile::tempdir().unwrap();
        let src = LinkSources {
            sysfs: tmp.path().into(),
            interface: "usb0".into(),
            lease_file: tmp.path().join("none"),
            read_addresses: false,
        };
        assert_eq!(read_status(&src).state, HostState::NoGadget);
    }

    #[test]
    fn lease_parsing_skips_junk() {
        let l = parse_leases("1 aa:bb 10.0.0.2 * *\nduid 00:01\ngarbage\n2 cc:dd notanip x y\n");
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].hostname, None);
    }
}
