//! Sample answers for `--mock`, so the web app can be developed off the Pi.

use sidecar_proto::{
    Request, Response, TailscaleDevice, TailscaleSummary, UsbDrive, UsbDriveState, WifiNetwork,
    WifiSecurity,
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
        // Development reads them from $SIDECAR_USB_DRIVES_DIR/sda1 and so on.
        Request::UsbDrives => Response::UsbDrives {
            drives: vec![
                drive("sda1", Some("HOLIDAY"), 64, "exfat", UsbDriveState::Ready),
                drive("sdb1", None, 1000, "ntfs", UsbDriveState::Encrypted),
            ],
        },
        Request::UsbDriveOpen { .. } | Request::UsbDriveEject { .. } => Response::Done,
        // Networking actions are simulated by netmock through the controller.
        other => Response::error(format!("{other} is handled by the network controller")),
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

fn drive(
    id: &str,
    label: Option<&str>,
    gb: u64,
    filesystem: &str,
    state: UsbDriveState,
) -> UsbDrive {
    UsbDrive {
        id: id.into(),
        label: label.map(Into::into),
        model: Some("SanDisk Ultra".into()),
        size_bytes: gb * 1_000_000_000,
        filesystem: filesystem.into(),
        state,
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
