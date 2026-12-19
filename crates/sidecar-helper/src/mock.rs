//! Sample answers for `--mock`, so the web app can be developed off the Pi.

use sidecar_proto::{
    InterfaceKind, NetworkInterface, NetworkSummary, Request, Response, TailscaleDevice,
    TailscaleSummary, WifiNetwork, WifiSecurity,
};

pub fn perform(req: Request) -> Response {
    match req {
        Request::WifiList { .. } => Response::WifiList {
            networks: vec![
                net("Home", 82, 5180, WifiSecurity::Wpa3, true),
                net("Cafe Guest", 64, 2437, WifiSecurity::Open, false),
                net("Office", 41, 5240, WifiSecurity::Enterprise, false),
                net("Neighbour 2.4", 23, 2462, WifiSecurity::Wpa2, false),
            ],
        },
        Request::NetworkStatus => Response::NetworkStatus(NetworkSummary {
            interfaces: vec![
                iface(
                    "usb0",
                    InterfaceKind::UsbHost,
                    "connected",
                    Some("USB Gadget (shared)"),
                    &["10.12.194.1/28"],
                    None,
                ),
                iface(
                    "wlan0",
                    InterfaceKind::Wifi,
                    "connected",
                    Some("Home"),
                    &["192.168.1.42/24"],
                    Some("192.168.1.1"),
                ),
                iface(
                    "eth0",
                    InterfaceKind::Ethernet,
                    "unavailable",
                    None,
                    &[],
                    None,
                ),
            ],
            primary: Some("wlan0".into()),
            connectivity: "full".into(),
        }),
        Request::WifiConnect { ssid, passphrase } => {
            // Lets the UI exercise both outcomes: "wrongpassword" fails.
            if passphrase.as_deref() == Some("wrongpassword") {
                Response::error(format!(
                    "could not join \"{ssid}\": wrong password, or the network refused the Pi"
                ))
            } else {
                Response::WifiConnected { ssid }
            }
        }
        // Setup keeps state, so main.rs answers it in mock mode.
        Request::SetupStatus | Request::SetInitialUser { .. } => Response::error("not mocked here"),
        Request::EndSignInSessions => Response::SignInSessionsEnded,
        Request::TailscaleStatus => Response::TailscaleStatus(TailscaleSummary {
            backend_state: "Running".into(),
            auth_url: None,
            tailnet: Some("example.ts.net".into()),
            this_device: Some(dev("sidecar", "linux", true, "100.101.102.103")),
            peers: vec![
                dev("home-nas", "linux", true, "100.64.0.2"),
                dev("desktop", "windows", false, "100.64.0.3"),
            ],
        }),
    }
}

fn net(ssid: &str, strength: u8, freq: u32, security: WifiSecurity, in_use: bool) -> WifiNetwork {
    WifiNetwork {
        ssid: ssid.into(),
        strength,
        frequency_mhz: freq,
        security,
        in_use,
        interface: "wlan0".into(),
    }
}

fn dev(name: &str, os: &str, online: bool, ip: &str) -> TailscaleDevice {
    TailscaleDevice {
        hostname: name.into(),
        dns_name: format!("{name}.example.ts.net"),
        os: os.into(),
        online,
        ips: vec![ip.into()],
    }
}

fn iface(
    name: &str,
    kind: InterfaceKind,
    state: &str,
    connection: Option<&str>,
    ipv4: &[&str],
    gateway: Option<&str>,
) -> NetworkInterface {
    NetworkInterface {
        name: name.into(),
        kind,
        state: state.into(),
        connection: connection.map(Into::into),
        ipv4: ipv4.iter().map(|s| s.to_string()).collect(),
        gateway: gateway.map(Into::into),
    }
}
