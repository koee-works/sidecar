//! Wire protocol between `sidecar-web` (unprivileged) and `sidecar-helper` (privileged).
//!
//! Transport: a Unix socket. The client writes exactly one JSON [`Request`] followed by a
//! newline, and the helper answers with one JSON [`Response`] followed by a newline, then
//! closes the connection. The set of actions is closed on purpose: the helper never runs
//! arbitrary commands, it only performs the actions listed in [`Request`].

use serde::{Deserialize, Serialize};

/// Default path of the helper's socket.
pub const DEFAULT_SOCKET_PATH: &str = "/run/sidecar/helper.sock";

/// Largest request the helper will read, in bytes.
pub const MAX_REQUEST_BYTES: usize = 4096;

/// Every action the helper can perform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    /// List visible Wi-Fi networks through NetworkManager.
    WifiList {
        /// Ask NetworkManager for a fresh scan before listing.
        #[serde(default)]
        rescan: bool,
    },
    /// Summarise Tailscale's state through its local API.
    TailscaleStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    WifiList { networks: Vec<WifiNetwork> },
    TailscaleStatus(TailscaleSummary),
    Error { message: String },
}

impl Response {
    pub fn error(message: impl Into<String>) -> Self {
        Response::Error {
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiSecurity {
    Open,
    Owe,
    Wep,
    Wpa,
    Wpa2,
    Wpa3,
    Enterprise,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    /// Signal strength, 0-100.
    pub strength: u8,
    pub frequency_mhz: u32,
    pub security: WifiSecurity,
    /// True when the Pi is currently connected to this network.
    pub in_use: bool,
    /// Name of the Wi-Fi interface that sees it, such as `wlan0`.
    pub interface: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleSummary {
    /// Tailscale's backend state: `Running`, `NeedsLogin`, `Stopped`, `NoState`, ...
    pub backend_state: String,
    /// Login link, present while the device waits to be authorised.
    pub auth_url: Option<String>,
    pub tailnet: Option<String>,
    pub this_device: Option<TailscaleDevice>,
    pub peers: Vec<TailscaleDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleDevice {
    pub hostname: String,
    pub dns_name: String,
    pub os: String,
    pub online: bool,
    pub ips: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_wire_format() {
        let r: Request = serde_json::from_str(r#"{"action":"wifi_list"}"#).unwrap();
        assert_eq!(r, Request::WifiList { rescan: false });
        let r: Request = serde_json::from_str(r#"{"action":"wifi_list","rescan":true}"#).unwrap();
        assert_eq!(r, Request::WifiList { rescan: true });
        let r: Request = serde_json::from_str(r#"{"action":"tailscale_status"}"#).unwrap();
        assert_eq!(r, Request::TailscaleStatus);
    }

    #[test]
    fn unknown_actions_are_rejected() {
        assert!(serde_json::from_str::<Request>(r#"{"action":"run_shell","cmd":"id"}"#).is_err());
    }

    #[test]
    fn error_round_trip() {
        let s = serde_json::to_string(&Response::error("nope")).unwrap();
        assert_eq!(s, r#"{"result":"error","message":"nope"}"#);
        assert_eq!(
            serde_json::from_str::<Response>(&s).unwrap(),
            Response::error("nope")
        );
    }
}
