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
    /// Summarise network interfaces, their addresses, and which one carries internet traffic.
    NetworkStatus,
    /// Join a Wi-Fi network that is currently in range.
    WifiConnect {
        ssid: String,
        /// Omitted for open networks.
        #[serde(default)]
        passphrase: Option<String>,
    },
    /// First-boot setup: has a sign-in user been created yet?
    SetupStatus,
    /// First-boot setup: create the first sign-in user. Refused once any user exists.
    SetInitialUser {
        username: String,
        /// Authelia-compatible argon2id PHC string, computed by the web app.
        password_hash: String,
    },
    /// Sign everyone out by restarting Authelia, whose sessions live in memory. Used when the
    /// USB cable is unplugged, so a borrowed computer keeps no live session.
    EndSignInSessions,
}

/// `[a-z][a-z0-9_-]{0,31}`
pub fn is_valid_username(u: &str) -> bool {
    let mut b = u.bytes();
    matches!(b.next(), Some(c) if c.is_ascii_lowercase())
        && u.len() <= 32
        && b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
}

/// An argon2id PHC string with only the characters PHC allows, so it can go into YAML
/// between single quotes.
pub fn is_valid_password_hash(h: &str) -> bool {
    h.starts_with("$argon2id$v=19$")
        && h.len() < 256
        && h.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"$=,+/.-".contains(&c))
}

impl Request {
    /// Checks the arguments of an action before anything acts on them.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Request::WifiConnect { ssid, passphrase } => {
                if ssid.is_empty() || ssid.len() > 32 {
                    return Err("a Wi-Fi network name is 1 to 32 bytes long".into());
                }
                if let Some(p) = passphrase {
                    let printable = p.bytes().all(|b| (0x20..0x7f).contains(&b));
                    let hex_key = p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit());
                    if !(hex_key || (printable && (8..=63).contains(&p.len()))) {
                        return Err("a Wi-Fi password is 8 to 63 printable characters".into());
                    }
                }
                Ok(())
            }
            Request::SetInitialUser {
                username,
                password_hash,
            } => {
                if !is_valid_username(username) {
                    return Err("a user name is 1 to 32 lowercase letters, digits, - or _, starting with a letter".into());
                }
                if !is_valid_password_hash(password_hash) {
                    return Err("malformed password hash".into());
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl std::fmt::Display for Request {
    /// For logs: never includes secrets.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Request::WifiList { rescan } => write!(f, "wifi_list(rescan={rescan})"),
            Request::TailscaleStatus => write!(f, "tailscale_status"),
            Request::NetworkStatus => write!(f, "network_status"),
            Request::SetupStatus => write!(f, "setup_status"),
            Request::EndSignInSessions => write!(f, "end_sign_in_sessions"),
            Request::SetInitialUser { username, .. } => {
                write!(f, "set_initial_user(username={username:?})")
            }
            Request::WifiConnect { ssid, passphrase } => write!(
                f,
                "wifi_connect(ssid={ssid:?}, passphrase={})",
                if passphrase.is_some() {
                    "<set>"
                } else {
                    "<none>"
                }
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    WifiList { networks: Vec<WifiNetwork> },
    TailscaleStatus(TailscaleSummary),
    NetworkStatus(NetworkSummary),
    WifiConnected { ssid: String },
    SetupStatus { users_exist: bool },
    InitialUserCreated { username: String },
    SignInSessionsEnded,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterfaceKind {
    Wifi,
    Ethernet,
    /// The USB link to the host computer.
    UsbHost,
    Vpn,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkInterface {
    pub name: String,
    pub kind: InterfaceKind,
    /// NetworkManager's state in words: `connected`, `disconnected`, `unavailable`, ...
    pub state: String,
    /// Name of the active connection profile, such as a Wi-Fi network name.
    pub connection: Option<String>,
    /// Addresses in CIDR form, such as `10.12.194.1/28`.
    pub ipv4: Vec<String>,
    pub gateway: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSummary {
    pub interfaces: Vec<NetworkInterface>,
    /// Interface that carries the default route (internet traffic), if any.
    pub primary: Option<String>,
    /// NetworkManager's connectivity check: `full`, `limited`, `portal`, `none`, `unknown`.
    pub connectivity: String,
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
    fn wifi_connect_validation() {
        let ok = |ssid: &str, p: Option<&str>| {
            Request::WifiConnect {
                ssid: ssid.into(),
                passphrase: p.map(Into::into),
            }
            .validate()
        };
        assert!(ok("Home", Some("password123")).is_ok());
        assert!(ok("Cafe", None).is_ok());
        assert!(ok("", None).is_err());
        assert!(ok(&"x".repeat(33), None).is_err());
        assert!(ok("Home", Some("short")).is_err());
        assert!(
            ok("Home", Some("bad\nnewline")).is_err(),
            "control characters"
        );
        assert!(ok("Home", Some("tab\there!!")).is_err());
        assert!(
            ok("Home", Some(&"a".repeat(64))).is_ok(),
            "64 hex digits is a raw key"
        );
        assert!(ok("Home", Some(&"z".repeat(64))).is_err());
    }

    #[test]
    fn setup_validation() {
        let req = |u: &str, h: &str| Request::SetInitialUser {
            username: u.into(),
            password_hash: h.into(),
        };
        let good = "$argon2id$v=19$m=65536,t=3,p=2$c2FsdHNhbHQ$aGFzaGhhc2g";
        assert!(req("karl", good).validate().is_ok());
        assert!(req("Karl", good).validate().is_err());
        assert!(req("1karl", good).validate().is_err());
        assert!(req("", good).validate().is_err());
        assert!(req("karl", "$2y$10$bcrypt").validate().is_err());
        assert!(req("karl", "$argon2id$v=19$m=1'\nadmin: x")
            .validate()
            .is_err());
        assert!(!req("karl", good).to_string().contains("argon2"));
    }

    #[test]
    fn display_hides_passphrase() {
        let r = Request::WifiConnect {
            ssid: "Home".into(),
            passphrase: Some("hunter2hunter2".into()),
        };
        assert!(!r.to_string().contains("hunter2"));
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
