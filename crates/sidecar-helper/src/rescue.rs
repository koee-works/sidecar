//! Phone rescue: a closed list of commands ([`RescueCommand`]) a phone can send when the
//! Sidecar's network isn't working, over Bluetooth ([`crate::bluetooth`]) or from the
//! rescue hotspot's page (served by sidecar-web on the hotspot address), plus the rescue
//! hotspot itself and its automatic start.
//!
//! The rescue hotspot is a WPA2 Wi-Fi network the Pi starts on its own radio. It starts by
//! itself after [`AUTO_AFTER`] without internet (once per outage, if the owner left that on),
//! and an automatically started one stops again when internet is back or after
//! [`AUTO_IDLE`] without a rescue command. One the owner started stays until turned off.
//!
//! A network behind a captive portal counts as offline, but the hotspot (which takes over
//! the Wi-Fi radio, and with it the portal network) waits: indefinitely while a computer is
//! on the USB cable to sign in from, and [`AUTO_AFTER_PORTAL`] otherwise.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sidecar_proto::{
    BluetoothDevice, BluetoothInfo, HotspotInfo, InterfaceKind, NetworkSummary, Request,
    RescueCommand, RescueReply, RescueSnapshot, RescueSummary, RescueVia, RescueWifi, Response,
    WifiSecurity,
};

use crate::bluetooth::{Bluetooth, PAIRING_WINDOW};
use crate::App;

const SETTINGS_FILE: &str = "rescue.json";
pub const AUTO_AFTER: Duration = Duration::from_secs(120);
pub const AUTO_IDLE: Duration = Duration::from_secs(600);
/// Offline because of a captive portal, with no computer on the USB cable to sign in from.
pub const AUTO_AFTER_PORTAL: Duration = Duration::from_secs(600);
/// How long a Wi-Fi network joined from a phone has to reach the internet.
const JOIN_CHECK: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    ssid: String,
    psk: String,
    #[serde(default = "yes")]
    auto_hotspot: bool,
    #[serde(default = "yes")]
    bluetooth: bool,
}

fn yes() -> bool {
    true
}

impl Settings {
    fn fresh() -> Result<Self> {
        let b = random_bytes::<16>()?;
        // No look-alike characters: it gets typed on a phone.
        const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
        let psk: String = b[..12]
            .iter()
            .map(|x| ALPHABET[*x as usize % ALPHABET.len()] as char)
            .collect();
        Ok(Settings {
            ssid: format!("Sidecar-rescue-{:02X}{:02X}", b[12], b[13]),
            psk,
            auto_hotspot: true,
            bluetooth: true,
        })
    }
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    use std::io::Read;
    let mut b = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .context("reading /dev/urandom")?;
    Ok(b)
}

#[derive(Default)]
struct Auto {
    outage_since: Option<Instant>,
    started_this_outage: bool,
    /// The running hotspot was started automatically.
    auto_active: bool,
    last_activity: Option<Instant>,
}

/// Simulated hardware for `--mock`.
#[derive(Default)]
struct Mock {
    hotspot: bool,
    phone_internet: bool,
    pairing_until: Option<Instant>,
    paired: Vec<BluetoothDevice>,
}

pub struct Rescue {
    mock: Option<Mutex<Mock>>,
    state_dir: std::path::PathBuf,
    settings: Mutex<Settings>,
    auto: Mutex<Auto>,
    pub bluetooth: Bluetooth,
}

impl Rescue {
    pub fn new(state_dir: &std::path::Path, mock: bool) -> Arc<Self> {
        let path = state_dir.join(SETTINGS_FILE);
        let settings = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Settings>(&t).ok());
        let settings = match settings {
            Some(s) => s,
            None => {
                let s = Settings::fresh().unwrap_or_else(|_| Settings {
                    ssid: "Sidecar-rescue".into(),
                    psk: "change-me-please".into(),
                    auto_hotspot: true,
                    bluetooth: true,
                });
                if !mock {
                    save(state_dir, &s);
                }
                s
            }
        };
        let mock = mock.then(|| {
            Mutex::new(Mock {
                paired: vec![BluetoothDevice {
                    address: "5C:1D:EC:00:00:01".into(),
                    name: "Pixel 9".into(),
                    connected: false,
                    can_share_internet: true,
                    sharing_internet: false,
                }],
                ..Default::default()
            })
        });
        Arc::new(Rescue {
            bluetooth: Bluetooth::new(settings.bluetooth),
            mock,
            state_dir: state_dir.into(),
            settings: Mutex::new(settings),
            auto: Default::default(),
        })
    }

    pub fn is_mock(&self) -> bool {
        self.mock.is_some()
    }

    /// Answers the rescue requests; `None` for everything else.
    pub async fn perform(app: &Arc<App>, req: &Request) -> Option<Response> {
        let me = &app.2;
        let result = match req {
            Request::Rescue { command, via } => Ok(Response::RescueReply(
                me.command(app, command.clone(), *via, None).await,
            )),
            Request::RescueStatus => me.summary(app).await.map(Response::RescueStatus),
            Request::RescueSettings {
                auto_hotspot,
                bluetooth,
            } => {
                let s = {
                    let mut s = me.settings.lock().unwrap();
                    if let Some(a) = auto_hotspot {
                        s.auto_hotspot = *a;
                    }
                    if let Some(b) = bluetooth {
                        s.bluetooth = *b;
                    }
                    s.clone()
                };
                me.bluetooth.set_enabled(s.bluetooth);
                if !me.is_mock() {
                    save(&me.state_dir, &s);
                }
                me.summary(app).await.map(Response::RescueStatus)
            }
            Request::BluetoothPairing { open } => {
                let r = match &me.mock {
                    Some(m) => {
                        m.lock().unwrap().pairing_until =
                            open.then(|| Instant::now() + PAIRING_WINDOW);
                        Ok(())
                    }
                    None => me.bluetooth.set_pairing(*open).await,
                };
                match r {
                    Ok(()) => me.summary(app).await.map(Response::RescueStatus),
                    Err(e) => Err(e),
                }
            }
            Request::BluetoothForget { address } => {
                let r = match &me.mock {
                    Some(m) => {
                        let mut m = m.lock().unwrap();
                        let before = m.paired.len();
                        m.paired
                            .retain(|d| !d.address.eq_ignore_ascii_case(address));
                        if m.paired.len() == before {
                            Err(anyhow!("no paired phone has that address"))
                        } else {
                            Ok(())
                        }
                    }
                    None => me.bluetooth.forget(address).await,
                };
                match r {
                    Ok(()) => me.summary(app).await.map(Response::RescueStatus),
                    Err(e) => Err(e),
                }
            }
            _ => return None,
        };
        Some(result.unwrap_or_else(|e| {
            tracing::warn!("rescue action failed: {e:#}");
            Response::error(format!("{e:#}"))
        }))
    }

    /// Runs one command and reports the state after it.
    pub async fn command(
        &self,
        app: &Arc<App>,
        cmd: RescueCommand,
        via: RescueVia,
        from_phone: Option<String>,
    ) -> RescueReply {
        if via != RescueVia::Dashboard {
            self.auto.lock().unwrap().last_activity = Some(Instant::now());
        }
        let mut networks = Vec::new();
        let outcome: Result<String> = match cmd {
            RescueCommand::Status => Ok("Here's how the Sidecar is doing.".into()),
            RescueCommand::Refresh => self.refresh().await,
            RescueCommand::Undo => undo(app).await,
            RescueCommand::WifiList => {
                match crate::perform(Request::WifiList { rescan: true }, app).await {
                    Response::WifiList { networks: list } => {
                        networks = list
                            .into_iter()
                            .take(12)
                            .map(|n| RescueWifi {
                                secured: n.security != WifiSecurity::Open,
                                ssid: n.ssid,
                                strength: n.strength,
                            })
                            .collect();
                        Ok(format!("{} networks in range.", networks.len()))
                    }
                    Response::Error { message } => Err(anyhow!(message)),
                    _ => Err(anyhow!("unexpected answer")),
                }
            }
            RescueCommand::JoinWifi { ssid, passphrase } => join_wifi(app, ssid, passphrase).await,
            RescueCommand::Hotspot { on } => self.set_hotspot(on, false).await.map(|()| {
                if on {
                    "Rescue hotspot on."
                } else {
                    "Rescue hotspot off."
                }
                .into()
            }),
            RescueCommand::PhoneInternet { on, address } => {
                // Over Bluetooth it's always the sender; only the dashboard may name a phone.
                let phone = match via {
                    RescueVia::Bluetooth => from_phone,
                    RescueVia::Dashboard => address,
                    RescueVia::Hotspot => None,
                };
                self.phone_internet(on, phone).await
            }
            RescueCommand::Sleep => power(app, Request::Sleep, "The Sidecar is asleep.").await,
            RescueCommand::Wake => power(app, Request::Wake, "The Sidecar is awake.").await,
            RescueCommand::Restart => {
                power(app, Request::Reboot, "Restarting. Give it about a minute.").await
            }
            RescueCommand::Shutdown => {
                power(
                    app,
                    Request::PowerOff,
                    "Shutting down. Unplug it once the light stops.",
                )
                .await
            }
        };
        let (ok, message) = match outcome {
            Ok(m) => (true, m),
            Err(e) => (false, capitalise(&format!("{e:#}"))),
        };
        RescueReply {
            ok,
            message,
            state: self.snapshot(app).await,
            networks,
        }
    }

    async fn refresh(&self) -> Result<String> {
        if self.is_mock() {
            return Ok("Asked 1 connection to reconnect. Check again in 30 seconds.".into());
        }
        let n = crate::nm::refresh_uplinks().await?;
        Ok(match n {
            0 => {
                "Everything that can connect already is. No other saved network is in range.".into()
            }
            1 => "Asked 1 connection to reconnect. Check again in 30 seconds.".into(),
            n => format!("Asked {n} connections to reconnect. Check again in 30 seconds."),
        })
    }

    async fn phone_internet(&self, on: bool, phone: Option<String>) -> Result<String> {
        if on && phone.is_none() {
            return Err(anyhow!(
                "send this from your phone over Bluetooth, or pick the phone on the dashboard"
            ));
        }
        if let Some(m) = &self.mock {
            m.lock().unwrap().phone_internet = on;
        } else {
            crate::nm::bt_pan_set(if on { phone.as_deref() } else { None }).await?;
        }
        Ok(if on {
            "Using your phone's internet over Bluetooth.".into()
        } else {
            "Stopped using your phone's internet.".into()
        })
    }

    pub async fn hotspot_active(&self) -> bool {
        match &self.mock {
            Some(m) => m.lock().unwrap().hotspot,
            None => crate::nm::rescue_hotspot_active().await.unwrap_or(false),
        }
    }

    async fn set_hotspot(&self, on: bool, automatic: bool) -> Result<()> {
        let (ssid, psk) = {
            let s = self.settings.lock().unwrap();
            (s.ssid.clone(), s.psk.clone())
        };
        match &self.mock {
            Some(m) => m.lock().unwrap().hotspot = on,
            None => {
                if on {
                    crate::radio::ensure_wifi(&self.state_dir).await?;
                }
                crate::nm::rescue_hotspot_set(on, &ssid, &psk).await?
            }
        }
        let mut a = self.auto.lock().unwrap();
        a.auto_active = on && automatic;
        if on {
            a.last_activity = Some(Instant::now());
        }
        tracing::info!(on, automatic, "rescue hotspot");
        Ok(())
    }

    async fn snapshot(&self, app: &Arc<App>) -> RescueSnapshot {
        let net = app.1.status().await.ok();
        let sleeping = matches!(
            crate::perform(Request::PowerStatus, app).await,
            Response::PowerStatus { sleeping: true }
        );
        let phone_internet = match &self.mock {
            Some(m) => m.lock().unwrap().phone_internet,
            None => !crate::nm::bt_pan_active()
                .await
                .unwrap_or_default()
                .is_empty(),
        };
        RescueSnapshot {
            internet: net.as_ref().and_then(describe_uplink),
            connectivity: net
                .as_ref()
                .map(|n| n.connectivity.clone())
                .unwrap_or_else(|| "unknown".into()),
            pending_change: net.as_ref().is_some_and(|n| n.pending_change.is_some()),
            sleeping,
            hotspot: self.hotspot_active().await,
            phone_internet,
        }
    }

    pub async fn summary(&self, app: &Arc<App>) -> Result<RescueSummary> {
        let s = self.settings.lock().unwrap().clone();
        let active = self.hotspot_active().await;
        let hotspot = HotspotInfo {
            active,
            url: format!("http://{}/", crate::nm::RESCUE_ADDRESS),
            ssid: s.ssid,
            password: s.psk,
            auto_start: s.auto_hotspot,
            needs_country: needs_country(app).await,
        };
        let bluetooth = match &self.mock {
            Some(m) => {
                let m = m.lock().unwrap();
                let left = m
                    .pairing_until
                    .map(|u| u.saturating_duration_since(Instant::now()).as_secs())
                    .unwrap_or(0);
                let mut devices = m.paired.clone();
                for d in &mut devices {
                    d.sharing_internet = m.phone_internet;
                }
                BluetoothInfo {
                    available: true,
                    enabled: s.bluetooth,
                    pairing_open: left > 0,
                    pairing_secs_left: left,
                    passkey: (left > 0).then(|| "482913".to_string()),
                    devices,
                }
            }
            None => {
                let (available, enabled, left, passkey) = self.bluetooth.snapshot();
                BluetoothInfo {
                    available,
                    enabled,
                    pairing_open: left > 0,
                    pairing_secs_left: left,
                    passkey,
                    devices: if available {
                        self.bluetooth.devices().await.unwrap_or_default()
                    } else {
                        Vec::new()
                    },
                }
            }
        };
        Ok(RescueSummary { hotspot, bluetooth })
    }

    /// Starts the rescue hotspot after a while without internet, and stops an automatic one
    /// when internet is back or nobody has used it for a while.
    pub async fn watch(app: Arc<App>) {
        let me = app.2.clone();
        let mut tick = tokio::time::interval(Duration::from_secs(15));
        loop {
            tick.tick().await;
            let Ok(net) = app.1.status().await else {
                continue;
            };
            let (online, wait) = assess(&net);
            // Without a Wi-Fi country it can't start. Not trying keeps the outage's one start
            // for when the owner has picked one.
            let wait = match wait {
                Some(_) if needs_country(&app).await => None,
                w => w,
            };
            let auto_enabled = me.settings.lock().unwrap().auto_hotspot;
            let now = Instant::now();
            let action = {
                let mut a = me.auto.lock().unwrap();
                decide(&mut a, online, auto_enabled, now, wait)
            };
            match action {
                AutoAction::Start => {
                    if !me.hotspot_active().await {
                        if let Err(e) = me.set_hotspot(true, true).await {
                            tracing::warn!("could not start the rescue hotspot: {e:#}");
                        }
                    }
                }
                AutoAction::Stop => {
                    if let Err(e) = me.set_hotspot(false, false).await {
                        tracing::warn!("could not stop the rescue hotspot: {e:#}");
                    }
                }
                AutoAction::Nothing => {}
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AutoAction {
    Start,
    Stop,
    Nothing,
}

/// Online, and how long an outage waits before the hotspot starts (`None`: hold it).
fn assess(net: &NetworkSummary) -> (bool, Option<Duration>) {
    let portal_only = net.portal.is_some() && !net.uplinks.iter().any(|u| u.healthy);
    if portal_only {
        let host_on_cable = net
            .usb
            .as_ref()
            .is_some_and(|u| !matches!(u.mode, sidecar_proto::UsbMode::Down));
        return (false, (!host_on_cable).then_some(AUTO_AFTER_PORTAL));
    }
    (
        net.primary.is_some() && net.connectivity != "none",
        Some(AUTO_AFTER),
    )
}

fn decide(
    a: &mut Auto,
    online: bool,
    auto_enabled: bool,
    now: Instant,
    wait: Option<Duration>,
) -> AutoAction {
    if online {
        a.outage_since = None;
        a.started_this_outage = false;
        if a.auto_active {
            return AutoAction::Stop;
        }
        return AutoAction::Nothing;
    }
    let since = *a.outage_since.get_or_insert(now);
    if a.auto_active {
        let idle = a
            .last_activity
            .map(|t| now.duration_since(t))
            .unwrap_or_default();
        if idle >= AUTO_IDLE {
            return AutoAction::Stop;
        }
        return AutoAction::Nothing;
    }
    let due = wait.is_some_and(|w| now.duration_since(since) >= w);
    if auto_enabled && !a.started_this_outage && due {
        a.started_this_outage = true;
        return AutoAction::Start;
    }
    AutoAction::Nothing
}

fn save(dir: &std::path::Path, s: &Settings) {
    let text = match serde_json::to_string_pretty(s) {
        Ok(t) => t,
        Err(_) => return,
    };
    if let Err(e) = crate::netctl::write_private(&dir.join(SETTINGS_FILE), &text) {
        tracing::warn!("could not save rescue settings: {e:#}");
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// "Wi-Fi Home", "Computer (USB)", ...
fn describe_uplink(n: &NetworkSummary) -> Option<String> {
    let primary = n.primary.as_ref()?;
    let i = n.interfaces.iter().find(|i| &i.name == primary)?;
    let kind = match i.kind {
        InterfaceKind::Wifi => "Wi-Fi",
        InterfaceKind::Ethernet => "Ethernet",
        InterfaceKind::UsbHost => "Computer (USB)",
        InterfaceKind::Vpn => "VPN",
        InterfaceKind::Other => "Phone or other",
    };
    Some(match (&i.kind, &i.connection) {
        (InterfaceKind::Wifi, Some(name)) => format!("{kind} {name}"),
        _ => kind.to_string(),
    })
}

async fn power(app: &Arc<App>, req: Request, done: &str) -> Result<String> {
    match crate::perform(req, app).await {
        Response::Error { message } => Err(anyhow!(message)),
        _ => Ok(done.into()),
    }
}

async fn needs_country(app: &Arc<App>) -> bool {
    matches!(
        crate::perform(Request::WifiRadio, app).await,
        Response::WifiRadio(r) if r.needs_country()
    )
}

async fn undo(app: &Arc<App>) -> Result<String> {
    let status = app.1.status().await?;
    let Some(p) = status.pending_change else {
        return Ok("Nothing to undo: no network change is waiting.".into());
    };
    match crate::perform(Request::RollbackChange { id: p.id }, app).await {
        Response::Error { message } => Err(anyhow!(message)),
        _ => Ok(format!("Undid \"{}\".", p.description)),
    }
}

/// Joins a network as a normal pending change, then confirms it on the phone's behalf once
/// it reaches the internet (the phone may lose its link to the Sidecar while it switches).
async fn join_wifi(app: &Arc<App>, ssid: String, passphrase: Option<String>) -> Result<String> {
    let req = Request::WifiConnect {
        ssid: ssid.clone(),
        passphrase: passphrase.filter(|p| !p.is_empty()),
    };
    let pending = match crate::perform(req, app).await {
        Response::ChangePending(p) => p,
        Response::Error { message } => return Err(anyhow!(message)),
        _ => return Err(anyhow!("unexpected answer")),
    };
    let Some(token) = pending.token.clone() else {
        return Err(anyhow!("the change came back without a confirmation token"));
    };
    let app = app.clone();
    tokio::spawn(async move {
        let deadline = Instant::now() + JOIN_CHECK;
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let Ok(n) = app.1.status().await else {
                continue;
            };
            let on_wifi = n
                .primary
                .as_ref()
                .and_then(|p| n.interfaces.iter().find(|i| &i.name == p))
                .is_some_and(|i| i.kind == InterfaceKind::Wifi);
            if on_wifi && n.connectivity == "full" {
                let r = crate::perform(
                    Request::ConfirmChange {
                        id: pending.id,
                        token: token.clone(),
                    },
                    &app,
                )
                .await;
                tracing::info!(
                    ok = !matches!(r, Response::Error { .. }),
                    "rescue: kept the new Wi-Fi"
                );
                return;
            }
        }
        tracing::info!("rescue: new Wi-Fi didn't reach the internet; it will be undone");
    });
    Ok(format!(
        "Joining {ssid}. The Sidecar keeps it if it reaches the internet within {} seconds, otherwise it goes back.",
        JOIN_CHECK.as_secs()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_hotspot_starts_once_per_outage_and_stops_when_online() {
        let t0 = Instant::now();
        let mut a = Auto::default();
        assert_eq!(
            decide(&mut a, false, true, t0, Some(AUTO_AFTER)),
            AutoAction::Nothing
        );
        assert_eq!(
            decide(&mut a, false, true, t0 + AUTO_AFTER, Some(AUTO_AFTER)),
            AutoAction::Start
        );
        a.auto_active = true;
        a.last_activity = Some(t0 + AUTO_AFTER);
        assert_eq!(
            decide(
                &mut a,
                false,
                true,
                t0 + AUTO_AFTER + Duration::from_secs(60),
                Some(AUTO_AFTER)
            ),
            AutoAction::Nothing
        );
        assert_eq!(
            decide(
                &mut a,
                false,
                true,
                t0 + AUTO_AFTER + AUTO_IDLE,
                Some(AUTO_AFTER)
            ),
            AutoAction::Stop
        );
        a.auto_active = false;
        // Same outage: not again.
        assert_eq!(
            decide(&mut a, false, true, t0 + AUTO_AFTER * 10, Some(AUTO_AFTER)),
            AutoAction::Nothing
        );
        // Back online, then a new outage starts the clock over.
        assert_eq!(
            decide(&mut a, true, true, t0 + AUTO_AFTER * 11, Some(AUTO_AFTER)),
            AutoAction::Nothing
        );
        let t1 = t0 + AUTO_AFTER * 12;
        assert_eq!(
            decide(&mut a, false, true, t1, Some(AUTO_AFTER)),
            AutoAction::Nothing
        );
        assert_eq!(
            decide(&mut a, false, true, t1 + AUTO_AFTER, Some(AUTO_AFTER)),
            AutoAction::Start
        );
        a.auto_active = true;
        assert_eq!(
            decide(&mut a, true, true, t1 + AUTO_AFTER * 2, Some(AUTO_AFTER)),
            AutoAction::Stop
        );
    }

    #[test]
    fn auto_hotspot_respects_setting() {
        let t0 = Instant::now();
        let mut a = Auto::default();
        decide(&mut a, false, false, t0, Some(AUTO_AFTER));
        assert_eq!(
            decide(&mut a, false, false, t0 + AUTO_AFTER * 2, Some(AUTO_AFTER)),
            AutoAction::Nothing
        );
    }

    #[test]
    fn portal_holds_the_hotspot_while_a_computer_can_sign_in() {
        use sidecar_proto::{CaptivePortal, UplinkKind, UplinkState, UsbLink, UsbMode};
        let mut net = NetworkSummary {
            primary: Some("wlan0".into()),
            connectivity: "portal".into(),
            uplinks: vec![UplinkState {
                kind: UplinkKind::KnownWifi,
                interface: "wlan0".into(),
                name: Some("Hotel".into()),
                connectivity: sidecar_proto::Connectivity::Portal,
                healthy: false,
                active: false,
                route_metric: 200,
            }],
            portal: Some(CaptivePortal {
                interface: "wlan0".into(),
                network: Some("Hotel".into()),
                sign_in: None,
            }),
            usb: Some(UsbLink {
                interface: "usb0".into(),
                mode: UsbMode::Shared {
                    address: "10.12.194.1".into(),
                },
                dashboard_address: Some("10.12.194.1".into()),
            }),
            ..Default::default()
        };
        assert_eq!(assess(&net), (false, None), "computer attached: hold");
        let t0 = Instant::now();
        let mut a = Auto::default();
        decide(&mut a, false, true, t0, None);
        assert_eq!(
            decide(&mut a, false, true, t0 + AUTO_AFTER * 30, None),
            AutoAction::Nothing
        );

        net.usb.as_mut().unwrap().mode = UsbMode::Down;
        assert_eq!(assess(&net), (false, Some(AUTO_AFTER_PORTAL)));
        let mut a = Auto::default();
        decide(&mut a, false, true, t0, Some(AUTO_AFTER_PORTAL));
        assert_eq!(
            decide(
                &mut a,
                false,
                true,
                t0 + AUTO_AFTER,
                Some(AUTO_AFTER_PORTAL)
            ),
            AutoAction::Nothing
        );
        assert_eq!(
            decide(
                &mut a,
                false,
                true,
                t0 + AUTO_AFTER_PORTAL,
                Some(AUTO_AFTER_PORTAL)
            ),
            AutoAction::Start
        );

        // Another uplink works: the portal doesn't matter.
        net.uplinks[0].healthy = true;
        assert_eq!(assess(&net), (true, Some(AUTO_AFTER)));
    }

    #[test]
    fn fresh_credentials_are_typeable() {
        let s = Settings::fresh().unwrap();
        assert!(s.ssid.starts_with("Sidecar-rescue-") && s.ssid.len() == 19);
        assert_eq!(s.psk.len(), 12);
        assert!(s
            .psk
            .bytes()
            .all(|b| b"abcdefghjkmnpqrstuvwxyz23456789".contains(&b)));
    }
}
