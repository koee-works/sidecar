//! The Bluetooth rescue remote: a small Bluetooth Low Energy service on the Pi's built-in
//! adapter, through BlueZ's D-Bus API.
//!
//! - **What a phone can do:** write one [`RescueCommand`] (JSON) to the command
//!   characteristic and read the [`RescueReply`] from the state characteristic (it also
//!   notifies). Nothing else: no files, no notes, no settings.
//! - **Who can:** both characteristics need an encrypted, authenticated (MITM-protected)
//!   link, so only a phone paired with a passkey works. Pairing is only possible while the
//!   owner opens a two-minute window from the dashboard, which shows the passkey to type
//!   on the phone (the Pi registers as a display-only device).
//! - **Privacy:** the advertisement carries the service UUID only, no device name, and only
//!   while the remote is on and at least one phone is paired (or a pairing window is open).
//!
//! Untested on hardware so far.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use sidecar_proto::{BluetoothDevice, RescueCommand, RescueReply};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, proxy, Connection};

/// Sidecar rescue service and its two characteristics.
pub const SERVICE_UUID: &str = "8f3c0a10-6b1e-4d6a-9a52-51dec0a00001";
pub const COMMAND_UUID: &str = "8f3c0a10-6b1e-4d6a-9a52-51dec0a00002";
pub const STATE_UUID: &str = "8f3c0a10-6b1e-4d6a-9a52-51dec0a00003";
/// Bluetooth network access point: the phone can share its internet (PAN).
const NAP_UUID: &str = "00001116-0000-1000-8000-00805f9b34fb";

const ADAPTER: &str = "/org/bluez/hci0";
const AGENT_PATH: &str = "/org/sidecar/agent";
const APP_PATH: &str = "/org/sidecar/rescue";
const SERVICE_PATH: &str = "/org/sidecar/rescue/service0";
const COMMAND_PATH: &str = "/org/sidecar/rescue/service0/char0";
const STATE_PATH: &str = "/org/sidecar/rescue/service0/char1";
const ADV_PATH: &str = "/org/sidecar/advertisement0";

pub const PAIRING_WINDOW: Duration = Duration::from_secs(120);
/// Largest command accepted over the air.
const MAX_COMMAND_BYTES: usize = 512;

/// Runs one rescue command. `Some(address)` is the phone that sent it.
pub type Runner = Arc<
    dyn Fn(RescueCommand, Option<String>) -> Pin<Box<dyn Future<Output = RescueReply> + Send>>
        + Send
        + Sync,
>;

#[derive(Default)]
struct Shared {
    pairing_until: Option<Instant>,
    passkey: Option<String>,
    enabled: bool,
    available: bool,
}

/// Handle the rest of the helper uses.
#[derive(Clone)]
pub struct Bluetooth {
    shared: Arc<Mutex<Shared>>,
}

impl Bluetooth {
    pub fn new(enabled: bool) -> Self {
        let b = Bluetooth {
            shared: Default::default(),
        };
        b.shared.lock().unwrap().enabled = enabled;
        b
    }

    pub fn set_enabled(&self, on: bool) {
        self.shared.lock().unwrap().enabled = on;
    }

    /// (available, enabled, pairing seconds left, passkey)
    pub fn snapshot(&self) -> (bool, bool, u64, Option<String>) {
        let s = self.shared.lock().unwrap();
        let left = s
            .pairing_until
            .map(|u| u.saturating_duration_since(Instant::now()).as_secs())
            .unwrap_or(0);
        (s.available, s.enabled, left, s.passkey.clone())
    }

    fn pairing_open(&self) -> bool {
        matches!(self.shared.lock().unwrap().pairing_until, Some(u) if u > Instant::now())
    }

    /// Opens or closes the pairing window.
    pub async fn set_pairing(&self, open: bool) -> Result<()> {
        let conn = system().await?;
        let adapter = adapter(&conn).await?;
        if open {
            power_on(&adapter).await?;
            adapter
                .set_discoverable_timeout(PAIRING_WINDOW.as_secs() as u32)
                .await
                .ok();
            adapter
                .set_pairable(true)
                .await
                .map_err(|e| failed("making Bluetooth pairable", e))?;
            adapter
                .set_discoverable(true)
                .await
                .map_err(|e| failed("making Bluetooth visible", e))?;
            let mut s = self.shared.lock().unwrap();
            s.pairing_until = Some(Instant::now() + PAIRING_WINDOW);
            s.passkey = None;
        } else {
            self.close_window(&adapter).await;
        }
        Ok(())
    }

    async fn close_window(&self, adapter: &AdapterProxy<'_>) {
        adapter.set_discoverable(false).await.ok();
        adapter.set_pairable(false).await.ok();
        let mut s = self.shared.lock().unwrap();
        s.pairing_until = None;
        s.passkey = None;
    }

    /// Paired phones.
    pub async fn devices(&self) -> Result<Vec<BluetoothDevice>> {
        let conn = system().await?;
        let pan = crate::nm::bt_pan_active().await.unwrap_or_default();
        let mut out = Vec::new();
        for (_, d) in paired_devices(&conn).await? {
            out.push(BluetoothDevice {
                sharing_internet: crate::nm::bt_pan_matches(&pan, &d.address),
                address: d.address,
                name: d.name,
                connected: d.connected,
                can_share_internet: d.uuids.iter().any(|u| u.eq_ignore_ascii_case(NAP_UUID)),
            });
        }
        Ok(out)
    }

    /// Unpairs a phone and deletes its internet-sharing profile.
    pub async fn forget(&self, address: &str) -> Result<()> {
        let conn = system().await?;
        let found = paired_devices(&conn)
            .await?
            .into_iter()
            .find(|(_, d)| d.address.eq_ignore_ascii_case(address));
        let Some((path, _)) = found else {
            return Err(anyhow!("no paired phone has that address"));
        };
        adapter(&conn).await?.remove_device(&path.as_ref()).await?;
        crate::nm::bt_pan_forget(address).await.ok();
        Ok(())
    }

    /// Keeps the agent, GATT service and advertisement registered while BlueZ is up.
    /// Retries every 30 s when there's no adapter yet (or ever).
    pub async fn run(self, run_command: Runner) {
        loop {
            match self.serve(run_command.clone()).await {
                Ok(()) => {}
                Err(e) => tracing::info!("Bluetooth remote not running: {e:#}"),
            }
            self.shared.lock().unwrap().available = false;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }

    async fn serve(&self, run_command: Runner) -> Result<()> {
        let conn = system().await?;
        let adapter = adapter(&conn).await?;
        adapter.set_pairable(false).await.ok();
        adapter.set_discoverable(false).await.ok();
        self.shared.lock().unwrap().available = true;

        let server = conn.object_server();
        server
            .at(
                AGENT_PATH,
                Agent {
                    bt: self.clone(),
                    conn: conn.clone(),
                },
            )
            .await?;
        server.at(APP_PATH, zbus::fdo::ObjectManager).await?;
        server.at(SERVICE_PATH, GattService).await?;
        server
            .at(
                COMMAND_PATH,
                CommandChar {
                    bt: self.clone(),
                    conn: conn.clone(),
                    run: run_command,
                },
            )
            .await?;
        server
            .at(
                STATE_PATH,
                StateChar {
                    value: b"{}".to_vec(),
                    notifying: false,
                },
            )
            .await?;
        server.at(ADV_PATH, Advertisement).await?;

        let agents = AgentManagerProxy::new(&conn).await?;
        let agent_path = ObjectPath::try_from(AGENT_PATH)?;
        agents
            .register_agent(&agent_path, "DisplayOnly")
            .await
            .context("registering the pairing agent")?;
        agents.request_default_agent(&agent_path).await.ok();
        GattManagerProxy::new(&conn)
            .await?
            .register_application(&ObjectPath::try_from(APP_PATH)?, HashMap::new())
            .await
            .context("registering the rescue service")?;
        tracing::info!("Bluetooth rescue remote ready");

        let adv = AdvertisingManagerProxy::new(&conn).await?;
        let adv_path = ObjectPath::try_from(ADV_PATH)?;
        let mut advertising = false;
        loop {
            // BlueZ restarted or the adapter went away: start over.
            if adapter.powered().await.is_err() {
                return Err(anyhow!("Bluetooth adapter went away"));
            }
            let (enabled, window, expired) = {
                let s = self.shared.lock().unwrap();
                let now = Instant::now();
                (
                    s.enabled,
                    matches!(s.pairing_until, Some(u) if u > now),
                    matches!(s.pairing_until, Some(u) if u <= now),
                )
            };
            if expired {
                self.close_window(&adapter).await;
            }
            let paired = paired_devices(&conn).await.unwrap_or_default();
            if window {
                // Trust phones that paired during the window, so they can reconnect later.
                for (path, d) in &paired {
                    if !d.trusted {
                        if let Ok(dev) = DeviceProxy::builder(&conn)
                            .path(path.clone())?
                            .build()
                            .await
                        {
                            dev.set_trusted(true).await.ok();
                            tracing::info!(address = %d.address, "Bluetooth phone paired");
                        }
                    }
                }
            }
            let want = window || (enabled && !paired.is_empty());
            if want && !advertising {
                if power_on(&adapter).await.is_ok() {
                    advertising = adv
                        .register_advertisement(&adv_path, HashMap::new())
                        .await
                        .is_ok();
                }
            } else if !want && advertising {
                adv.unregister_advertisement(&adv_path).await.ok();
                advertising = false;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

async fn system() -> Result<Connection> {
    Connection::system()
        .await
        .context("could not reach the system D-Bus")
}

async fn adapter(conn: &Connection) -> Result<AdapterProxy<'static>> {
    let a = AdapterProxy::builder(conn).path(ADAPTER)?.build().await?;
    a.address().await.context("no Bluetooth adapter")?;
    Ok(a)
}

const BLUETOOTH_FAILED: &str =
    "Bluetooth couldn't switch on. Try again in a moment, or restart the Sidecar";

/// Logs what BlueZ said and gives the owner a message they can act on.
fn failed(what: &str, e: zbus::Error) -> anyhow::Error {
    tracing::warn!("{what}: {e}");
    anyhow!(BLUETOOTH_FAILED)
}

/// Switches the adapter on and waits until it is. Raspberry Pi OS starts with radios blocked,
/// and BlueZ can't power a blocked adapter, so a refusal unblocks it and tries again.
async fn power_on(adapter: &AdapterProxy<'_>) -> Result<()> {
    if adapter.powered().await.unwrap_or(false) {
        return Ok(());
    }
    if let Err(e) = adapter.set_powered(true).await {
        tracing::info!("Bluetooth didn't switch on ({e}); unblocking the radio");
        crate::radio::unblock().await?;
    }
    let mut last = None;
    for _ in 0..10 {
        if adapter.powered().await.unwrap_or(false) {
            return Ok(());
        }
        // BlueZ may already be switching it on after the unblock, and answers "busy" then.
        last = adapter.set_powered(true).await.err();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    if adapter.powered().await.unwrap_or(false) {
        return Ok(());
    }
    tracing::warn!("Bluetooth stayed off: {last:?}");
    Err(anyhow!(BLUETOOTH_FAILED))
}

struct DeviceFacts {
    address: String,
    name: String,
    connected: bool,
    trusted: bool,
    uuids: Vec<String>,
}

async fn paired_devices(conn: &Connection) -> Result<Vec<(OwnedObjectPath, DeviceFacts)>> {
    let om = zbus::fdo::ObjectManagerProxy::builder(conn)
        .destination("org.bluez")?
        .path("/")?
        .build()
        .await?;
    let mut out = Vec::new();
    for (path, ifaces) in om.get_managed_objects().await? {
        let Some(d) = ifaces.get("org.bluez.Device1") else {
            continue;
        };
        let get_bool = |k: &str| {
            d.get(k)
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(false)
        };
        let get_str = |k: &str| {
            d.get(k)
                .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
                .unwrap_or_default()
        };
        if !get_bool("Paired") {
            continue;
        }
        let uuids = d
            .get("UUIDs")
            .and_then(|v| Vec::<String>::try_from(v.try_clone().ok()?).ok())
            .unwrap_or_default();
        out.push((
            path,
            DeviceFacts {
                address: get_str("Address"),
                name: get_str("Alias"),
                connected: get_bool("Connected"),
                trusted: get_bool("Trusted"),
                uuids,
            },
        ));
    }
    Ok(out)
}

async fn device_address(conn: &Connection, path: &OwnedObjectPath) -> Option<String> {
    DeviceProxy::builder(conn)
        .path(path.clone())
        .ok()?
        .build()
        .await
        .ok()?
        .address()
        .await
        .ok()
}

async fn device_trusted(conn: &Connection, path: &OwnedObjectPath) -> bool {
    match DeviceProxy::builder(conn).path(path.clone()) {
        Ok(b) => match b.build().await {
            Ok(d) => d.trusted().await.unwrap_or(false) && d.paired().await.unwrap_or(false),
            Err(_) => false,
        },
        Err(_) => false,
    }
}

// --------------------------------------------------------------------- BlueZ proxies

#[proxy(interface = "org.bluez.Adapter1", default_service = "org.bluez")]
trait Adapter {
    fn remove_device(&self, device: &ObjectPath<'_>) -> zbus::Result<()>;
    #[zbus(property)]
    fn address(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn powered(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_powered(&self, v: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn set_discoverable(&self, v: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn set_discoverable_timeout(&self, v: u32) -> zbus::Result<()>;
    #[zbus(property)]
    fn set_pairable(&self, v: bool) -> zbus::Result<()>;
}

#[proxy(interface = "org.bluez.Device1", default_service = "org.bluez")]
trait Device {
    #[zbus(property)]
    fn address(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn paired(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn trusted(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_trusted(&self, v: bool) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.bluez.AgentManager1",
    default_service = "org.bluez",
    default_path = "/org/bluez"
)]
trait AgentManager {
    fn register_agent(&self, agent: &ObjectPath<'_>, capability: &str) -> zbus::Result<()>;
    fn request_default_agent(&self, agent: &ObjectPath<'_>) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.bluez.GattManager1",
    default_service = "org.bluez",
    default_path = "/org/bluez/hci0"
)]
trait GattManager {
    fn register_application(
        &self,
        application: &ObjectPath<'_>,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.bluez.LEAdvertisingManager1",
    default_service = "org.bluez",
    default_path = "/org/bluez/hci0"
)]
trait AdvertisingManager {
    fn register_advertisement(
        &self,
        advertisement: &ObjectPath<'_>,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<()>;
    fn unregister_advertisement(&self, advertisement: &ObjectPath<'_>) -> zbus::Result<()>;
}

// --------------------------------------------------------------------- our objects

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum BluezError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
    NotPermitted(String),
    InvalidValueLength(String),
}

/// Pairing agent: display-only, so the phone types the passkey the dashboard shows.
struct Agent {
    bt: Bluetooth,
    conn: Connection,
}

#[interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {}

    fn request_pin_code(&self, _device: OwnedObjectPath) -> Result<String, BluezError> {
        Err(BluezError::Rejected("PIN codes are not supported".into()))
    }

    fn display_pin_code(&self, _device: OwnedObjectPath, _pincode: String) {}

    fn request_passkey(&self, _device: OwnedObjectPath) -> Result<u32, BluezError> {
        Err(BluezError::Rejected(
            "the Sidecar shows the passkey instead".into(),
        ))
    }

    fn display_passkey(&self, _device: OwnedObjectPath, passkey: u32, _entered: u16) {
        if self.bt.pairing_open() {
            self.bt.shared.lock().unwrap().passkey = Some(format!("{passkey:06}"));
        }
    }

    /// Numeric comparison (both sides show a number): accepted only while the window is open,
    /// and the number is put on the dashboard so the owner can compare.
    fn request_confirmation(
        &self,
        _device: OwnedObjectPath,
        passkey: u32,
    ) -> Result<(), BluezError> {
        if !self.bt.pairing_open() {
            return Err(BluezError::Rejected("pairing is closed".into()));
        }
        self.bt.shared.lock().unwrap().passkey = Some(format!("{passkey:06}"));
        Ok(())
    }

    fn request_authorization(&self, _device: OwnedObjectPath) -> Result<(), BluezError> {
        if self.bt.pairing_open() {
            Ok(())
        } else {
            Err(BluezError::Rejected("pairing is closed".into()))
        }
    }

    async fn authorize_service(
        &self,
        device: OwnedObjectPath,
        _uuid: String,
    ) -> Result<(), BluezError> {
        if self.bt.pairing_open() || device_trusted(&self.conn, &device).await {
            Ok(())
        } else {
            Err(BluezError::Rejected("not a paired phone".into()))
        }
    }

    fn cancel(&self) {
        self.bt.shared.lock().unwrap().passkey = None;
    }
}

struct GattService;

#[interface(name = "org.bluez.GattService1")]
impl GattService {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> String {
        SERVICE_UUID.into()
    }
    #[zbus(property)]
    fn primary(&self) -> bool {
        true
    }
}

struct CommandChar {
    bt: Bluetooth,
    conn: Connection,
    run: Runner,
}

#[interface(name = "org.bluez.GattCharacteristic1")]
impl CommandChar {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> String {
        COMMAND_UUID.into()
    }
    #[zbus(property)]
    fn service(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(SERVICE_PATH).expect("static path")
    }
    #[zbus(property)]
    fn flags(&self) -> Vec<String> {
        vec!["encrypt-authenticated-write".into()]
    }

    async fn write_value(
        &self,
        value: Vec<u8>,
        options: HashMap<String, OwnedValue>,
    ) -> Result<(), BluezError> {
        if !self.bt.shared.lock().unwrap().enabled {
            return Err(BluezError::NotPermitted(
                "the Bluetooth remote is turned off".into(),
            ));
        }
        if value.len() > MAX_COMMAND_BYTES {
            return Err(BluezError::InvalidValueLength("command too long".into()));
        }
        let command: RescueCommand = serde_json::from_slice(&value)
            .map_err(|_| BluezError::Rejected("unknown command".into()))?;
        let device = options
            .get("device")
            .and_then(|v| OwnedObjectPath::try_from(v.try_clone().ok()?).ok());
        let address = match &device {
            Some(p) => device_address(&self.conn, p).await,
            None => None,
        };
        tracing::info!(
            ?command,
            address = address.as_deref().unwrap_or("?"),
            "Bluetooth rescue command"
        );
        // Answer the write at once; the result arrives on the state characteristic.
        let run = self.run.clone();
        let conn = self.conn.clone();
        tokio::spawn(async move {
            let reply = run(command, address).await;
            if let Err(e) = publish(&conn, &reply).await {
                tracing::warn!("could not publish the rescue reply: {e:#}");
            }
        });
        Ok(())
    }
}

/// Puts a reply in the state characteristic and notifies a subscribed phone.
async fn publish(conn: &Connection, reply: &RescueReply) -> Result<()> {
    let iface = conn
        .object_server()
        .interface::<_, StateChar>(STATE_PATH)
        .await?;
    let mut bytes = serde_json::to_vec(reply)?;
    if bytes.len() > MAX_COMMAND_BYTES {
        // Too big for one read (a long Wi-Fi list): drop networks until it fits.
        let mut r = reply.clone();
        while serde_json::to_vec(&r)?.len() > MAX_COMMAND_BYTES && r.networks.pop().is_some() {}
        bytes = serde_json::to_vec(&r)?;
    }
    iface.get_mut().await.value = bytes;
    let notifying = iface.get().await.notifying;
    if notifying {
        iface
            .get()
            .await
            .value_changed(iface.signal_emitter())
            .await?;
    }
    Ok(())
}

struct StateChar {
    value: Vec<u8>,
    notifying: bool,
}

#[interface(name = "org.bluez.GattCharacteristic1")]
impl StateChar {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> String {
        STATE_UUID.into()
    }
    #[zbus(property)]
    fn service(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(SERVICE_PATH).expect("static path")
    }
    #[zbus(property)]
    fn flags(&self) -> Vec<String> {
        vec!["encrypt-authenticated-read".into(), "notify".into()]
    }
    #[zbus(property)]
    fn value(&self) -> Vec<u8> {
        self.value.clone()
    }

    fn read_value(&self, options: HashMap<String, OwnedValue>) -> Vec<u8> {
        let offset = options
            .get("offset")
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(0) as usize;
        self.value.get(offset..).unwrap_or_default().to_vec()
    }

    fn start_notify(&mut self) {
        self.notifying = true;
    }

    fn stop_notify(&mut self) {
        self.notifying = false;
    }
}

struct Advertisement;

#[interface(name = "org.bluez.LEAdvertisement1")]
impl Advertisement {
    #[zbus(property, name = "Type")]
    fn kind(&self) -> String {
        "peripheral".into()
    }
    #[zbus(property, name = "ServiceUUIDs")]
    fn service_uuids(&self) -> Vec<String> {
        vec![SERVICE_UUID.into()]
    }
    fn release(&self) {}
}
