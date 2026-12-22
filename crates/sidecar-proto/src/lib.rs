//! Wire protocol between `sidecar-web` (unprivileged) and `sidecar-helper` (privileged).
//!
//! Transport: a Unix socket. The client writes exactly one JSON [`Request`] followed by a
//! newline, and the helper answers with one JSON [`Response`] followed by a newline, then
//! closes the connection. The set of actions is closed on purpose: the helper never runs
//! arbitrary commands, it only performs the actions listed in [`Request`].

use serde::{Deserialize, Serialize};

/// Default path of the helper's socket.
pub const DEFAULT_SOCKET_PATH: &str = "/run/sidecar/helper.sock";

/// Largest request the helper will read, in bytes. Big enough for a WireGuard config with a
/// handful of peers.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// Largest WireGuard config accepted, in bytes.
pub const MAX_WIREGUARD_CONFIG_BYTES: usize = 8 * 1024;

/// Largest OpenVPN config accepted, in bytes (inline certificates make them big).
pub const MAX_OPENVPN_CONFIG_BYTES: usize = 48 * 1024;

/// Names that belong to built-in VPNs rather than imported profiles.
pub const BUILTIN_VPN_NAMES: &[&str] = &["tailscale", "netbird"];

/// Countries with Wi-Fi rules in Linux's wireless-regdb (ISO 3166-1 alpha-2). The radio stays
/// off until the owner picks one.
pub const WIFI_COUNTRIES: &[&str] = &[
    "AD", "AE", "AF", "AI", "AL", "AM", "AR", "AS", "AT", "AU", "AW", "AZ", "BA", "BB", "BD", "BE",
    "BF", "BG", "BH", "BL", "BM", "BN", "BO", "BR", "BS", "BT", "BW", "BY", "BZ", "CA", "CF", "CH",
    "CI", "CL", "CN", "CO", "CR", "CU", "CX", "CY", "CZ", "DE", "DK", "DM", "DO", "DZ", "EC", "EE",
    "EG", "ES", "ET", "FI", "FM", "FO", "FR", "GB", "GD", "GE", "GF", "GH", "GI", "GL", "GP", "GR",
    "GT", "GU", "GY", "HK", "HN", "HR", "HT", "HU", "ID", "IE", "IL", "IM", "IN", "IR", "IS", "IT",
    "JM", "JO", "JP", "KE", "KH", "KN", "KP", "KR", "KW", "KY", "KZ", "LB", "LC", "LI", "LK", "LS",
    "LT", "LU", "LV", "MA", "MC", "MD", "ME", "MF", "MH", "MK", "MN", "MO", "MP", "MQ", "MR", "MT",
    "MU", "MV", "MW", "MX", "MY", "NA", "NG", "NI", "NL", "NO", "NP", "NZ", "OM", "PA", "PE", "PF",
    "PG", "PH", "PK", "PL", "PM", "PR", "PT", "PW", "PY", "QA", "RE", "RO", "RS", "RU", "RW", "SA",
    "SE", "SG", "SI", "SK", "SM", "SN", "SR", "SV", "SX", "SY", "TC", "TD", "TG", "TH", "TN", "TR",
    "TT", "TW", "TZ", "UA", "UG", "US", "UY", "UZ", "VA", "VC", "VE", "VI", "VN", "VU", "WF", "WS",
    "YE", "YT", "ZA", "ZW",
];

pub fn is_wifi_country(c: &str) -> bool {
    WIFI_COUNTRIES.contains(&c)
}

/// Open USB drives appear here, one directory per [`UsbDrive::id`].
pub const USB_DRIVES_DIR: &str = "/run/sidecar-usb";

/// The kernel's name for a USB (SCSI) disk or one of its partitions: `sda`, `sdb1`. The id ends
/// up in a path and a unit name, so nothing else gets through.
pub fn is_usb_drive_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("sd") else {
        return false;
    };
    let disk = rest.trim_end_matches(|c: char| c.is_ascii_digit());
    let partition = &rest[disk.len()..];
    (1..=2).contains(&disk.len())
        && disk.bytes().all(|b| b.is_ascii_lowercase())
        && partition.len() <= 3
        && !partition.starts_with('0')
}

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
    /// Is the Wi-Fi radio on, and which country's rules does it follow?
    WifiRadio,
    /// Set the country Wi-Fi is used in, which also turns the radio on.
    WifiCountrySet { country: String },
    /// Summarise Tailscale's state through its local API.
    TailscaleStatus,
    /// Summarise network interfaces, their addresses, and which one carries internet traffic.
    NetworkStatus,
    /// Join a Wi-Fi network that is currently in range. Runs as a pending change: it is
    /// rolled back unless confirmed with [`Request::ConfirmChange`].
    WifiConnect {
        ssid: String,
        /// Omitted for open networks.
        #[serde(default)]
        passphrase: Option<String>,
    },
    /// Keep a pending change. Sent by the browser once it can still reach the dashboard.
    ConfirmChange { id: u64, token: String },
    /// Undo a pending change now instead of waiting for the timeout.
    RollbackChange { id: u64 },
    /// Turn Tailscale on. Answers with a login link when the device needs authorising.
    TailscaleUp {
        /// A Headscale (or other self-hosted) control server. Empty string: back to
        /// Tailscale's own. Left out: keep the current one.
        #[serde(default)]
        login_server: Option<String>,
        /// Pre-authorised key, so no browser sign-in is needed.
        #[serde(default)]
        auth_key: Option<String>,
    },
    /// Turn Tailscale off (stays logged in). Pending change, since the browser may be
    /// reaching the dashboard over Tailscale.
    TailscaleDown,
    /// Change Tailscale settings for the Pi's own traffic. Pending change.
    TailscaleSetPrefs {
        /// Use subnet routes other devices advertise (reach home services).
        #[serde(default)]
        accept_routes: Option<bool>,
        #[serde(default)]
        exit_node: ExitNodeChoice,
    },
    /// Validate a wg-quick style config and save it as a WireGuard profile (not activated).
    WireguardImport { name: String, config: String },
    /// Validate an `.ovpn` client config and save it as an OpenVPN profile (not activated).
    OpenvpnImport {
        name: String,
        config: String,
        /// For configs with `auth-user-pass`.
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        password: Option<String>,
    },
    /// Log NetBird in (setup key, or browser sign-in when none is given) and connect.
    NetbirdUp {
        #[serde(default)]
        setup_key: Option<String>,
        /// Self-hosted management server; the NetBird cloud when left out.
        #[serde(default)]
        management_url: Option<String>,
    },
    /// Join a ZeroTier network. Pending change.
    ZerotierJoin {
        /// 16 hex digits.
        network_id: String,
        /// Let the network route all of the Pi's traffic (an exit node). Off by default.
        #[serde(default)]
        allow_default: bool,
    },
    /// Leave a ZeroTier network. Pending change.
    ZerotierLeave { network_id: String },
    /// Bring a saved VPN profile up. Pending change.
    VpnActivate { name: String },
    /// Take a VPN profile down. Pending change.
    VpnDeactivate { name: String },
    /// Remove a saved WireGuard profile.
    VpnDelete { name: String },
    /// Change network settings (fields left out stay as they are). Pending change.
    NetSettingsSet {
        #[serde(default)]
        dashboard_on_networks: Option<bool>,
        #[serde(default)]
        kill_switch: Option<bool>,
    },
    /// Open (or close) a sign-in session for the network behind a captive portal: the
    /// portal's page can then be opened in the host's browser through the Sidecar.
    PortalSignIn { open: bool },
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
    /// The host's browser says what time it is. The Pi has no clock battery, so after a boot
    /// without internet its clock can be days or weeks behind, and its HTTPS certificates then
    /// look expired to the browser. Applied only while the clock hasn't been set over the
    /// network (NTP), and only forward.
    SetClockFromHost { unix_ms: u64 },
    /// Is the Sidecar asleep?
    PowerStatus,
    /// Shut the Sidecar down. Answers first, then powers off a moment later.
    PowerOff,
    /// Restart the Sidecar. Answers first, then reboots a moment later.
    Reboot,
    /// Low-power mode: radios that aren't carrying the connection off, slowest CPU speed,
    /// optional services stopped. The USB link stays up so the dashboard can wake it.
    Sleep,
    /// Leave low-power mode and put everything back as it was.
    Wake,
    /// Which version runs, whether a newer one is out, and how an update is going.
    UpdateStatus,
    /// Ask GitHub whether there's a newer version. Answers right away; the result shows up in
    /// [`Request::UpdateStatus`].
    UpdateCheck,
    /// Download the newer version the last check found, install it and restart. It takes no
    /// version or address: the updater only ever installs what Sidecar's own key has signed.
    UpdateInstall,
    /// Look for updates once a day, or only when asked.
    UpdateAutoCheck { on: bool },
    /// One command from the rescue remote (Bluetooth), the rescue hotspot page, or the
    /// dashboard. A closed list, so a phone can never do more than these.
    Rescue {
        command: RescueCommand,
        #[serde(default)]
        via: RescueVia,
    },
    /// Rescue hotspot and Bluetooth remote state, for the dashboard.
    RescueStatus,
    /// Change rescue settings (fields left out stay as they are).
    RescueSettings {
        #[serde(default)]
        auto_hotspot: Option<bool>,
        #[serde(default)]
        bluetooth: Option<bool>,
    },
    /// Let a new phone pair over Bluetooth for two minutes (or close that window).
    BluetoothPairing { open: bool },
    /// Remove a paired phone.
    BluetoothForget { address: String },
    /// List file systems on drives plugged into the Pi's USB ports.
    UsbDrives,
    /// Open (mount) one of them under [`USB_DRIVES_DIR`], read-only if it can't be written to.
    /// It closes by itself when the drive is unplugged.
    UsbDriveOpen {
        /// [`UsbDrive::id`] from the list, such as `sda1`.
        id: String,
    },
    /// Finish writing to a drive and close every open file system on it, so it can be unplugged.
    UsbDriveEject { id: String },
}

/// Commands a phone may send. Nothing here reads or changes the user's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum RescueCommand {
    /// Just report the state.
    Status,
    /// Rescan Wi-Fi and reconnect saved networks that are down or have no internet.
    Refresh,
    /// Undo the network change that is waiting for confirmation.
    Undo,
    /// Networks in range (names, strength, security only).
    WifiList,
    /// Join a Wi-Fi network. Kept if it reaches the internet within 45 s, else undone.
    JoinWifi {
        ssid: String,
        #[serde(default)]
        passphrase: Option<String>,
    },
    /// Start or stop the rescue Wi-Fi hotspot.
    Hotspot {
        on: bool,
    },
    /// Use (or stop using) a paired phone's internet over Bluetooth: the phone sending this
    /// over Bluetooth, or from the dashboard the paired phone with `address`.
    PhoneInternet {
        on: bool,
        #[serde(default)]
        address: Option<String>,
    },
    Sleep,
    Wake,
    Restart,
    Shutdown,
}

/// Where a rescue command came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RescueVia {
    #[default]
    Dashboard,
    Hotspot,
    /// Over Bluetooth, from the paired phone with this address.
    Bluetooth,
}

/// Answer to a rescue command: what happened, plus a short state summary small enough for
/// one Bluetooth read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RescueReply {
    pub ok: bool,
    pub message: String,
    pub state: RescueSnapshot,
    /// Only for `wifi_list`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub networks: Vec<RescueWifi>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RescueWifi {
    pub ssid: String,
    pub strength: u8,
    pub secured: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RescueSnapshot {
    /// What carries the internet, such as "Wi-Fi Home" or "Computer (USB)". None: offline.
    pub internet: Option<String>,
    /// `full`, `limited`, `portal`, `none` or `unknown`.
    pub connectivity: String,
    pub sleeping: bool,
    pub hotspot: bool,
    pub phone_internet: bool,
    /// A network change is waiting for confirmation (so `undo` would do something).
    pub pending_change: bool,
}

/// Rescue state for the dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RescueSummary {
    pub hotspot: HotspotInfo,
    pub bluetooth: BluetoothInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HotspotInfo {
    pub active: bool,
    pub ssid: String,
    pub password: String,
    /// The rescue page's address while the hotspot is on.
    pub url: String,
    /// Start it by itself after two minutes without internet.
    pub auto_start: bool,
    /// Can't start: the Wi-Fi radio waits for a country.
    #[serde(default)]
    pub needs_country: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BluetoothInfo {
    /// The Pi has a working Bluetooth adapter.
    pub available: bool,
    /// The user wants the rescue remote on.
    pub enabled: bool,
    pub pairing_open: bool,
    #[serde(default)]
    pub pairing_secs_left: u64,
    /// The code to type on the phone, while a phone is pairing.
    #[serde(default)]
    pub passkey: Option<String>,
    pub devices: Vec<BluetoothDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothDevice {
    pub address: String,
    pub name: String,
    pub connected: bool,
    /// The phone offers internet sharing over Bluetooth.
    pub can_share_internet: bool,
    pub sharing_internet: bool,
}

/// `AA:BB:CC:DD:EE:FF`
pub fn is_bluetooth_address(a: &str) -> bool {
    a.len() == 17
        && a.split(':').count() == 6
        && a.split(':')
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn check_wifi_join(ssid: &str, passphrase: &Option<String>) -> Result<(), String> {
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

/// What to do with Tailscale's exit node.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ExitNodeChoice {
    #[default]
    Keep,
    Clear,
    /// Send the Pi's own internet traffic through this peer (its Tailscale IP).
    Use {
        ip: String,
    },
}

fn check_https_url(u: &str, what: &str) -> Result<(), String> {
    if !u.starts_with("https://")
        || u.len() > 256
        || u.len() <= "https://".len()
        || u.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("the {what} must be an https:// address"));
    }
    Ok(())
}

fn check_key(k: &str, what: &str) -> Result<(), String> {
    if k.is_empty() || k.len() > 256 || !k.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(format!("that {what} doesn't look right"));
    }
    Ok(())
}

/// A ZeroTier network id: 16 hex digits.
pub fn is_zerotier_network_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn check_import_name(name: &str) -> Result<(), String> {
    if BUILTIN_VPN_NAMES.contains(&name) {
        return Err(format!("\"{name}\" is reserved for the built-in VPN"));
    }
    check_profile_name(name)
}

fn check_profile_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err("a VPN profile name is 1 to 32 letters, digits, '-' or '_'".into())
    }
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

/// Times a host may set the clock to: 2026-01-01 to 2100-01-01 (Unix milliseconds).
pub const CLOCK_FROM_HOST_MIN_MS: u64 = 1_767_225_600_000;
pub const CLOCK_FROM_HOST_MAX_MS: u64 = 4_102_444_800_000;

impl Request {
    /// Checks the arguments of an action before anything acts on them.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Request::SetClockFromHost { unix_ms } => {
                if (CLOCK_FROM_HOST_MIN_MS..CLOCK_FROM_HOST_MAX_MS).contains(unix_ms) {
                    Ok(())
                } else {
                    Err("that time is out of range".into())
                }
            }
            Request::WifiCountrySet { country } => {
                if is_wifi_country(country) {
                    Ok(())
                } else {
                    Err("pick a country from the list".into())
                }
            }
            Request::WifiConnect { ssid, passphrase } => check_wifi_join(ssid, passphrase),
            Request::Rescue {
                command: RescueCommand::JoinWifi { ssid, passphrase },
                ..
            } => check_wifi_join(ssid, passphrase),
            Request::Rescue {
                command:
                    RescueCommand::PhoneInternet {
                        address: Some(address),
                        ..
                    },
                ..
            }
            | Request::BluetoothForget { address } => {
                if !is_bluetooth_address(address) {
                    return Err("that isn't a Bluetooth address".into());
                }
                Ok(())
            }
            Request::UsbDriveOpen { id } | Request::UsbDriveEject { id } => {
                if !is_usb_drive_id(id) {
                    return Err("that isn't a USB drive".into());
                }
                Ok(())
            }
            Request::ConfirmChange { token, .. } => {
                if token.is_empty() || token.len() > 128 {
                    return Err("invalid confirmation token".into());
                }
                Ok(())
            }
            Request::WireguardImport { name, config } => {
                check_import_name(name)?;
                if config.len() > MAX_WIREGUARD_CONFIG_BYTES {
                    return Err("that WireGuard config is too large".into());
                }
                Ok(())
            }
            Request::OpenvpnImport {
                name,
                config,
                username,
                password,
            } => {
                check_import_name(name)?;
                if config.len() > MAX_OPENVPN_CONFIG_BYTES {
                    return Err("that OpenVPN config is too large".into());
                }
                for v in [username, password].into_iter().flatten() {
                    if v.is_empty() || v.len() > 256 || v.chars().any(char::is_control) {
                        return Err("the VPN username or password is invalid".into());
                    }
                }
                Ok(())
            }
            Request::NetbirdUp {
                setup_key,
                management_url,
            } => {
                if let Some(k) = setup_key {
                    check_key(k, "NetBird setup key")?;
                }
                if let Some(u) = management_url {
                    check_https_url(u, "NetBird management URL")?;
                }
                Ok(())
            }
            Request::TailscaleUp {
                login_server,
                auth_key,
            } => {
                if let Some(u) = login_server.as_deref().filter(|u| !u.is_empty()) {
                    check_https_url(u, "login server")?;
                }
                if let Some(k) = auth_key {
                    check_key(k, "auth key")?;
                }
                Ok(())
            }
            Request::ZerotierJoin { network_id, .. } | Request::ZerotierLeave { network_id } => {
                if !is_zerotier_network_id(network_id) {
                    return Err("a ZeroTier network ID is 16 characters, 0-9 and a-f".into());
                }
                Ok(())
            }
            Request::VpnActivate { name }
            | Request::VpnDeactivate { name }
            | Request::VpnDelete { name } => {
                if BUILTIN_VPN_NAMES.contains(&name.as_str()) {
                    return Ok(());
                }
                check_profile_name(name)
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
            Request::WifiRadio => write!(f, "wifi_radio"),
            Request::WifiCountrySet { country } => write!(f, "wifi_country_set({country:?})"),
            Request::TailscaleStatus => write!(f, "tailscale_status"),
            Request::NetworkStatus => write!(f, "network_status"),
            Request::SetupStatus => write!(f, "setup_status"),
            Request::EndSignInSessions => write!(f, "end_sign_in_sessions"),
            Request::SetClockFromHost { unix_ms } => {
                write!(f, "set_clock_from_host(unix_ms={unix_ms})")
            }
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
            Request::ConfirmChange { id, .. } => write!(f, "confirm_change(id={id})"),
            Request::RollbackChange { id } => write!(f, "rollback_change(id={id})"),
            Request::TailscaleUp {
                login_server,
                auth_key,
            } => write!(
                f,
                "tailscale_up(login_server={login_server:?}, auth_key={})",
                if auth_key.is_some() {
                    "<set>"
                } else {
                    "<none>"
                }
            ),
            Request::ZerotierJoin {
                network_id,
                allow_default,
            } => write!(
                f,
                "zerotier_join({network_id}, allow_default={allow_default})"
            ),
            Request::ZerotierLeave { network_id } => write!(f, "zerotier_leave({network_id})"),
            Request::TailscaleDown => write!(f, "tailscale_down"),
            Request::TailscaleSetPrefs {
                accept_routes,
                exit_node,
            } => write!(
                f,
                "tailscale_set_prefs(accept_routes={accept_routes:?}, exit_node={exit_node:?})"
            ),
            // The config holds a private key: never log it.
            Request::WireguardImport { name, config } => write!(
                f,
                "wireguard_import(name={name:?}, config=<{} bytes>)",
                config.len()
            ),
            Request::OpenvpnImport {
                name,
                config,
                username,
                ..
            } => write!(
                f,
                "openvpn_import(name={name:?}, config=<{} bytes>, username={})",
                config.len(),
                if username.is_some() {
                    "<set>"
                } else {
                    "<none>"
                }
            ),
            Request::NetbirdUp {
                setup_key,
                management_url,
            } => write!(
                f,
                "netbird_up(setup_key={}, management_url={management_url:?})",
                if setup_key.is_some() {
                    "<set>"
                } else {
                    "<none>"
                }
            ),
            Request::VpnActivate { name } => write!(f, "vpn_activate({name:?})"),
            Request::VpnDeactivate { name } => write!(f, "vpn_deactivate({name:?})"),
            Request::VpnDelete { name } => write!(f, "vpn_delete({name:?})"),
            Request::PowerStatus => write!(f, "power_status"),
            Request::UpdateStatus => write!(f, "update_status"),
            Request::UpdateCheck => write!(f, "update_check"),
            Request::UpdateInstall => write!(f, "update_install"),
            Request::UpdateAutoCheck { on } => write!(f, "update_auto_check(on={on})"),
            Request::PowerOff => write!(f, "power_off"),
            Request::Reboot => write!(f, "reboot"),
            Request::Sleep => write!(f, "sleep"),
            Request::Wake => write!(f, "wake"),
            // The Wi-Fi password must never reach the logs.
            Request::Rescue { command, via } => match command {
                RescueCommand::JoinWifi { ssid, .. } => {
                    write!(f, "rescue(join_wifi {ssid:?}, via={via:?})")
                }
                other => write!(f, "rescue({other:?}, via={via:?})"),
            },
            Request::RescueStatus => write!(f, "rescue_status"),
            Request::RescueSettings {
                auto_hotspot,
                bluetooth,
            } => write!(
                f,
                "rescue_settings(auto_hotspot={auto_hotspot:?}, bluetooth={bluetooth:?})"
            ),
            Request::BluetoothPairing { open } => write!(f, "bluetooth_pairing(open={open})"),
            Request::PortalSignIn { open } => write!(f, "portal_sign_in(open={open})"),
            Request::BluetoothForget { address } => write!(f, "bluetooth_forget({address})"),
            Request::UsbDrives => write!(f, "usb_drives"),
            Request::UsbDriveOpen { id } => write!(f, "usb_drive_open({id:?})"),
            Request::UsbDriveEject { id } => write!(f, "usb_drive_eject({id:?})"),
            Request::NetSettingsSet {
                dashboard_on_networks,
                kill_switch,
            } => write!(
                f,
                "net_settings_set(dashboard_on_networks={dashboard_on_networks:?}, kill_switch={kill_switch:?})"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    WifiList {
        networks: Vec<WifiNetwork>,
    },
    WifiRadio(WifiRadio),
    TailscaleStatus(TailscaleSummary),
    NetworkStatus(Box<NetworkSummary>),
    /// A change was applied and waits for confirmation (or rolls back on its own).
    ChangePending(PendingChange),
    ChangeConfirmed {
        id: u64,
    },
    ChangeRolledBack {
        id: u64,
    },
    TailscaleLogin {
        backend_state: String,
        auth_url: Option<String>,
    },
    /// NetBird login: connected, or waiting for the user to sign in at `auth_url`.
    NetbirdLogin {
        status: String,
        auth_url: Option<String>,
        /// Code to check on the sign-in page.
        user_code: Option<String>,
    },
    /// Done; nothing else to report.
    Done,
    SetupStatus {
        users_exist: bool,
    },
    InitialUserCreated {
        username: String,
    },
    SignInSessionsEnded,
    /// Answer to `SetClockFromHost`: whether the clock was moved.
    ClockFromHost {
        changed: bool,
    },
    PowerStatus {
        sleeping: bool,
    },
    UpdateStatus(UpdateStatus),
    RescueReply(RescueReply),
    RescueStatus(RescueSummary),
    /// A captive portal sign-in session is open.
    PortalSignIn(PortalSignIn),
    UsbDrives {
        drives: Vec<UsbDrive>,
    },
    Error {
        message: String,
    },
}

impl Response {
    pub fn error(message: impl Into<String>) -> Self {
        Response::Error {
            message: message.into(),
        }
    }
}

/// One file system on a USB drive (a drive with two partitions is two of these).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbDrive {
    /// The kernel's name, such as `sda1`. Only good until the drive is unplugged.
    pub id: String,
    /// The label its owner gave it, if any.
    pub label: Option<String>,
    /// Maker and model, such as "SanDisk Ultra".
    pub model: Option<String>,
    pub size_bytes: u64,
    /// As udev names it: `vfat`, `exfat`, `ntfs`, `ext4`...
    pub filesystem: String,
    pub state: UsbDriveState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsbDriveState {
    /// Plugged in, not opened yet.
    Ready,
    /// Readable under [`USB_DRIVES_DIR`].
    Open,
    /// Encrypted (BitLocker, LUKS): Sidecar can't open it.
    Encrypted,
    /// A format Sidecar doesn't read, such as Apple's.
    Unsupported,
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

/// Software updates, for the dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateStatus {
    /// The installed version, such as `v0.5.0`. Empty when unknown.
    pub current: String,
    /// False on a Sidecar installed from source (`deploy/install.sh`), which has no updater.
    pub supported: bool,
    pub phase: UpdatePhase,
    /// How much of the download is done, 0 to 100.
    pub progress: Option<u8>,
    /// A newer, signed version, if the last check found one.
    pub available: Option<UpdateOffer>,
    /// When the last successful check was (Unix seconds).
    pub checked_at: Option<u64>,
    /// Why the last check or install stopped before changing anything.
    pub error: Option<String>,
    /// How the last update that got as far as restarting ended.
    pub last: Option<UpdateOutcome>,
    pub auto_check: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    Downloading,
    /// Copying files. Losing power now means going back to the old version.
    Installing,
    Restarting,
    /// Restarted into the new version, which has yet to show that it works.
    Trial,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateOffer {
    pub version: String,
    /// Download size in bytes.
    pub size: u64,
    /// The release's page, with what's new.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateOutcome {
    pub from: String,
    pub to: String,
    pub ok: bool,
    /// Why it went back to `from`.
    pub reason: Option<String>,
    /// Unix seconds.
    pub at: u64,
}

/// The Wi-Fi radio's switch and country.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiRadio {
    pub enabled: bool,
    /// Chosen in Sidecar. None on a Pi whose country was set another way, too.
    pub country: Option<String>,
}

impl WifiRadio {
    /// Off because nobody has picked a country yet (not because the Sidecar is asleep).
    pub fn needs_country(&self) -> bool {
        !self.enabled && self.country.is_none()
    }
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSummary {
    pub interfaces: Vec<NetworkInterface>,
    /// Interface that carries the default route (internet traffic), if any.
    pub primary: Option<String>,
    /// NetworkManager's connectivity check: `full`, `limited`, `portal`, `none`, `unknown`.
    pub connectivity: String,

    // Filled in by the networking layer (crates/sidecar-net); absent from older helpers.
    /// Internet uplinks in preference order, with the one in use marked.
    #[serde(default)]
    pub uplinks: Vec<UplinkState>,
    /// No uplink has worked for a while: offer Wi-Fi setup.
    #[serde(default)]
    pub setup_needed: bool,
    /// Interface of an uplink stuck behind a captive portal.
    #[serde(default)]
    pub captive_portal: Option<String>,
    /// The USB link to the host and the dashboard's current address.
    #[serde(default)]
    pub usb: Option<UsbLink>,
    #[serde(default)]
    pub vpn: Vec<VpnProfileInfo>,
    /// A change waiting for confirmation (without its token).
    #[serde(default)]
    pub pending_change: Option<PendingChange>,
    #[serde(default)]
    pub settings: Option<NetSettings>,
    /// The VPN kill switch, when it is holding.
    #[serde(default)]
    pub kill_switch: Option<KillSwitchState>,
    /// A network that wants a sign-in on its web page, and the sign-in session if open.
    #[serde(default)]
    pub portal: Option<CaptivePortal>,
}

/// A network behind a captive portal (hotel or cafe sign-in page).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptivePortal {
    pub interface: String,
    /// The network's name, such as the Wi-Fi network.
    #[serde(default)]
    pub network: Option<String>,
    /// Open while the user is signing in.
    #[serde(default)]
    pub sign_in: Option<PortalSignIn>,
}

/// An open sign-in session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalSignIn {
    /// Open this in the host's browser: the portal's page, fetched through the Sidecar.
    pub url: String,
    /// Seconds until the session closes by itself.
    pub expires_in_secs: u64,
}

/// User network settings, kept by the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetSettings {
    /// The dashboard also answers on Wi-Fi, Ethernet and VPNs other than Tailscale. Off:
    /// only the USB link and Tailscale.
    #[serde(default)]
    pub dashboard_on_networks: bool,
    /// Block the Pi's own internet traffic outside the tunnel while a full-tunnel VPN is on.
    #[serde(default = "default_true")]
    pub kill_switch: bool,
}

fn default_true() -> bool {
    true
}

impl Default for NetSettings {
    fn default() -> Self {
        NetSettings {
            dashboard_on_networks: false,
            kill_switch: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillSwitchState {
    /// Full-tunnel VPNs the user has on.
    pub armed_for: Vec<String>,
    /// None of them is connected, so the Pi has no internet until one reconnects or the
    /// user turns it off.
    pub blocking: bool,
}

// ---- Networking types ----

/// The kinds of internet uplink, in Sidecar's default order of preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UplinkKind {
    Ethernet,
    /// A saved Wi-Fi network that isn't a phone hotspot.
    KnownWifi,
    /// The host computer sharing its internet over the USB cable (host ICS).
    HostShared,
    /// A phone: Wi-Fi hotspot (metered) or USB tethering.
    PhoneHotspot,
}

/// NetworkManager's view of whether a link reaches the internet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Connectivity {
    Unknown,
    None,
    /// Behind a captive portal (hotel or cafe sign-in page).
    Portal,
    Limited,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UplinkState {
    pub kind: UplinkKind,
    pub interface: String,
    /// SSID or connection name, when there is one.
    pub name: Option<String>,
    pub connectivity: Connectivity,
    /// Carrier, an address and internet: usable right now.
    pub healthy: bool,
    /// The uplink the Pi's traffic goes out of.
    pub active: bool,
    pub route_metric: u32,
}

/// How the USB link to the host is set up (rpi-usb-gadget's two profiles).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum UsbMode {
    /// No host, or the gadget link is down.
    Down,
    /// The Pi serves DHCP to the host (default 10.12.194.1/28).
    Shared { address: String },
    /// The host shares its internet and the Pi is a DHCP client.
    Client {
        lease: String,
        gateway: String,
        host: HostSharing,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostSharing {
    WindowsIcs,
    MacInternetSharing,
    LinuxShared,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbLink {
    pub interface: String,
    pub mode: UsbMode,
    /// The address the browser should use right now (stable within a mode).
    pub dashboard_address: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VpnKind {
    Tailscale,
    Wireguard,
    Openvpn,
    Netbird,
    Zerotier,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VpnProfileInfo {
    pub name: String,
    pub kind: VpnKind,
    pub active: bool,
    /// Sends all of the Pi's own internet traffic through the tunnel.
    pub full_tunnel: bool,
    /// A short note for the user, such as which server it uses or that it waits for approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingChange {
    pub id: u64,
    /// Present only in the answer to the request that started the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub description: String,
    /// Seconds left before the change is undone automatically.
    pub rollback_in_secs: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wifi_countries() {
        let set = |c: &str| Request::WifiCountrySet { country: c.into() }.validate();
        assert!(set("US").is_ok());
        for bad in ["us", "XX", "", "USA", "00", "U\n"] {
            assert!(set(bad).is_err(), "{bad:?}");
        }
        let radio = |enabled, country: Option<&str>| WifiRadio {
            enabled,
            country: country.map(Into::into),
        };
        assert!(radio(false, None).needs_country());
        assert!(!radio(true, None).needs_country(), "set up outside Sidecar");
        assert!(!radio(false, Some("US")).needs_country(), "asleep");
    }

    #[test]
    fn usb_drive_ids() {
        for good in ["sda", "sda1", "sdb12", "sdaa3"] {
            assert!(is_usb_drive_id(good), "{good:?}");
        }
        for bad in [
            "",
            "sd",
            "sd1",
            "sda0",
            "sda1234",
            "sdabc",
            "mmcblk0p2",
            "loop0",
            "sda1/..",
            "../sda1",
            "sdA1",
            "sda 1",
            "sda1\n",
            "nvme0n1",
            "sda1a",
        ] {
            assert!(!is_usb_drive_id(bad), "{bad:?}");
            assert!(Request::UsbDriveOpen { id: bad.into() }.validate().is_err());
            assert!(Request::UsbDriveEject { id: bad.into() }
                .validate()
                .is_err());
        }
    }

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
    fn rescue_wire_format_and_logging() {
        let r: Request = serde_json::from_str(
            r#"{"action":"rescue","command":{"cmd":"join_wifi","ssid":"Cafe","passphrase":"hunter2hunter2"}}"#,
        )
        .unwrap();
        assert!(r.validate().is_ok());
        let logged = r.to_string();
        assert!(logged.contains("Cafe") && !logged.contains("hunter2"));
        let bad: Request = serde_json::from_str(
            r#"{"action":"rescue","command":{"cmd":"join_wifi","ssid":"","passphrase":null}}"#,
        )
        .unwrap();
        assert!(bad.validate().is_err());
        assert!(serde_json::from_str::<RescueCommand>(r#"{"cmd":"rm_rf"}"#).is_err());
        assert!(is_bluetooth_address("AA:bb:01:23:45:67"));
        assert!(!is_bluetooth_address("AA:bb:01:23:45"));
        assert!(!is_bluetooth_address("AA:bb:01:23:45:6g"));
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
    fn network_requests_wire_format() {
        let r: Request =
            serde_json::from_str(r#"{"action":"tailscale_set_prefs","accept_routes":true}"#)
                .unwrap();
        assert_eq!(
            r,
            Request::TailscaleSetPrefs {
                accept_routes: Some(true),
                exit_node: ExitNodeChoice::Keep
            }
        );
        let r: Request = serde_json::from_str(
            r#"{"action":"tailscale_set_prefs","exit_node":{"mode":"use","ip":"100.64.0.2"}}"#,
        )
        .unwrap();
        assert!(matches!(
            r,
            Request::TailscaleSetPrefs {
                exit_node: ExitNodeChoice::Use { .. },
                ..
            }
        ));
        let r: Request =
            serde_json::from_str(r#"{"action":"confirm_change","id":4,"token":"ab"}"#).unwrap();
        assert_eq!(
            r,
            Request::ConfirmChange {
                id: 4,
                token: "ab".into()
            }
        );
    }

    #[test]
    fn network_request_validation_and_logging() {
        let wg = |name: &str, config: &str| Request::WireguardImport {
            name: name.into(),
            config: config.into(),
        };
        assert!(wg("home", "[Interface]").validate().is_ok());
        assert!(wg("home vpn", "").validate().is_err());
        assert!(wg("home", &"x".repeat(MAX_WIREGUARD_CONFIG_BYTES + 1))
            .validate()
            .is_err());
        let shown = wg("home", "PrivateKey = SECRET").to_string();
        assert!(!shown.contains("SECRET"), "{shown}");
        assert!(Request::VpnActivate {
            name: "../x".into()
        }
        .validate()
        .is_err());
        assert!(Request::ConfirmChange {
            id: 1,
            token: String::new()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn openvpn_and_netbird_validation() {
        let ovpn = |name: &str, pw: Option<&str>| Request::OpenvpnImport {
            name: name.into(),
            config: "client".into(),
            username: Some("alice".into()),
            password: pw.map(Into::into),
        };
        assert!(ovpn("work", Some("pw")).validate().is_ok());
        assert!(ovpn("netbird", Some("pw")).validate().is_err(), "reserved");
        assert!(ovpn("work", Some("a\nb")).validate().is_err());
        let shown = ovpn("work", Some("hunter2")).to_string();
        assert!(
            !shown.contains("hunter2") && !shown.contains("alice"),
            "{shown}"
        );

        let nb = |k: Option<&str>, u: Option<&str>| Request::NetbirdUp {
            setup_key: k.map(Into::into),
            management_url: u.map(Into::into),
        };
        assert!(nb(None, None).validate().is_ok());
        assert!(nb(Some("A1B2-C3"), Some("https://nb.example.net"))
            .validate()
            .is_ok());
        assert!(nb(Some("has space"), None).validate().is_err());
        assert!(nb(None, Some("http://insecure")).validate().is_err());
        assert!(!nb(Some("SECRETKEY"), None)
            .to_string()
            .contains("SECRETKEY"));
        assert!(Request::VpnActivate {
            name: "netbird".into()
        }
        .validate()
        .is_ok());
    }

    #[test]
    fn zerotier_and_headscale_requests() {
        // The old bare form still parses.
        let r: Request = serde_json::from_str(r#"{"action":"tailscale_up"}"#).unwrap();
        assert_eq!(
            r,
            Request::TailscaleUp {
                login_server: None,
                auth_key: None
            }
        );
        let up = |u: Option<&str>, k: Option<&str>| Request::TailscaleUp {
            login_server: u.map(Into::into),
            auth_key: k.map(Into::into),
        };
        assert!(up(Some("https://hs.example.net"), Some("abc123"))
            .validate()
            .is_ok());
        assert!(
            up(Some(""), None).validate().is_ok(),
            "empty = back to Tailscale"
        );
        assert!(up(Some("http://hs.example.net"), None).validate().is_err());
        assert!(!up(None, Some("tskey-SECRET"))
            .to_string()
            .contains("SECRET"));

        let join = |id: &str| Request::ZerotierJoin {
            network_id: id.into(),
            allow_default: false,
        };
        assert!(join("8056c2e21c000001").validate().is_ok());
        assert!(join("8056c2e21c00000").validate().is_err());
        assert!(join("8056c2e21c00000z").validate().is_err());
    }

    #[test]
    fn older_summaries_still_parse() {
        let s: NetworkSummary =
            serde_json::from_str(r#"{"interfaces":[],"primary":null,"connectivity":"full"}"#)
                .unwrap();
        assert!(s.uplinks.is_empty() && s.usb.is_none() && !s.setup_needed);
    }

    #[test]
    fn pending_change_hides_missing_token() {
        let p = PendingChange {
            id: 3,
            token: None,
            description: "x".into(),
            rollback_in_secs: 10,
        };
        assert!(!serde_json::to_string(&p).unwrap().contains("token"));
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
