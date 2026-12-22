//! The networking controller: runs the uplink supervisor, keeps the USB address stable, and
//! puts every risky change behind apply, confirm or roll back.
//!
//! Policy lives in `sidecar-net`; this file wires it to NetworkManager and tailscaled (or to
//! the simulated network under `--mock`).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use sidecar_net::address::{self, AddressPlan, UsbObservation};
use sidecar_net::change::{token_from_bytes, ChangeManager, BACKSTOP_MARGIN};
use sidecar_net::cidr::Cidr;
use sidecar_net::firewall::{FirewallPlan, KillSwitch, VPN_DAEMON_CGROUPS};
use sidecar_net::openvpn::{self, OpenVpnConfig};
use sidecar_net::portal::{self, PortalSession};
use sidecar_net::uplink::{Decision, LinkObservation, Policy, Supervisor};
use sidecar_net::vpn;
use sidecar_net::zerotier::ZtNetwork;
use sidecar_proto::{
    CaptivePortal, ExitNodeChoice, KillSwitchState, NetSettings, NetworkSummary, PendingChange,
    PortalSignIn, Request, Response, UsbLink, VpnKind, VpnProfileInfo,
};
use zbus::zvariant::OwnedObjectPath;

use crate::netmock::{MockNet, MockState};
use crate::{netbird, network, nm, tsctl, zerotier};

/// How often the supervisor looks at the links.
pub const TICK: Duration = Duration::from_secs(3);

pub enum Backend {
    Nm {
        tailscale_socket: PathBuf,
        netbird_socket: PathBuf,
        /// Root-only directory for imported certificates and keys.
        state_dir: PathBuf,
        /// ZeroTier One's home directory (holds the local API token).
        zerotier_home: PathBuf,
    },
    Mock(MockNet),
}

/// What to restore if a change isn't confirmed.
#[derive(Debug)]
pub enum Snapshot {
    Nm(OwnedObjectPath),
    /// The LocalAPI patch that undoes the change.
    Tailscale(Value),
    /// Whether NetBird was connected before.
    Netbird(bool),
    /// A ZeroTier network and, if this device was a member, its `allowDefault` setting.
    Zerotier {
        id: String,
        before: Option<bool>,
    },
    /// The network settings before the change.
    Settings(NetSettings),
    Mock(Box<MockState>),
}

#[derive(Default)]
struct Observed {
    decision: Option<Decision>,
    plan: Option<AddressPlan>,
    vpn: Vec<VpnProfileInfo>,
    usb_interface: Option<String>,
}

/// User settings and the kill switch, persisted in the state directory.
#[derive(Default)]
struct Persistent {
    settings: NetSettings,
    kill: KillSwitch,
    /// What was last handed to `nft` (ruleset plus the daemons' cgroup identities).
    firewall_key: Option<String>,
    firewall: String,
}

const SETTINGS_FILE: &str = "net-settings.json";
const KILL_SWITCH_FILE: &str = "killswitch";
/// Loaded by sidecar-firewall.path / .service with `nft -f`.
pub const FIREWALL_FILE: &str = "firewall.nft";

/// Writes a root-only file in place (the path unit reacts to the write being closed).
pub(crate) fn write_private(path: &std::path::Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("could not write {}", path.display()))?;
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    Ok(())
}

/// Writes a file the unprivileged sign-in proxy can read (it holds nothing secret), creating
/// its directory. Written to a temporary name and renamed, so the proxy never reads half.
pub(crate) fn write_public(path: &std::path::Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(dir)
            .with_context(|| format!("could not create {}", dir.display()))?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&tmp)
        .with_context(|| format!("could not write {}", tmp.display()))?;
    f.set_permissions(std::fs::Permissions::from_mode(0o644))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

/// The VPN daemons running now, with their cgroup's inode so a restarted daemon (new
/// cgroup, same path) makes the ruleset load again.
fn daemon_cgroups() -> (Vec<String>, String) {
    use std::os::unix::fs::MetadataExt;
    let mut names = Vec::new();
    let mut key = String::new();
    for c in VPN_DAEMON_CGROUPS {
        if let Ok(m) = std::fs::metadata(std::path::Path::new("/sys/fs/cgroup").join(c)) {
            names.push(c.to_string());
            key.push_str(&format!("{c}={};", m.ino()));
        }
    }
    (names, key)
}

/// An open captive portal sign-in.
struct PortalState {
    session: PortalSession,
    url: String,
    opened: Instant,
    expires: Instant,
    last_check: Option<Instant>,
}

/// How often NetworkManager is asked to re-check connectivity while a sign-in is open.
const PORTAL_CHECK_EVERY: Duration = Duration::from_secs(6);
/// The mock pretends the user signed in this long after opening the page.
const MOCK_SIGN_IN_AFTER: Duration = Duration::from_secs(15);

pub struct NetCtl {
    backend: Backend,
    /// Where the sign-in session file goes (`sidecar-portal.path` watches it). `None`: no file
    /// (tests, or mock mode without `--portal-session`).
    portal_file: Option<PathBuf>,
    portal: Mutex<Option<PortalState>>,
    /// Held for the whole of a change, so changes never interleave.
    changes: tokio::sync::Mutex<ChangeManager<Snapshot>>,
    supervisor: Mutex<Supervisor>,
    observed: Mutex<Observed>,
    persistent: Mutex<Persistent>,
}

/// Errors worth showing the user verbatim.
fn user_error(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{e}")
}

fn openvpn_dir(state_dir: &std::path::Path, name: &str) -> PathBuf {
    state_dir.join("openvpn").join(name)
}

/// Writes the inline certificates and keys to root-only files. Returns (vpn.data key, path).
fn write_blobs(dir: &std::path::Path, cfg: &OpenVpnConfig) -> Result<Vec<(&'static str, String)>> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if dir.exists() {
        std::fs::remove_dir_all(dir).with_context(|| format!("clearing {}", dir.display()))?;
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let mut out = Vec::new();
    for b in &cfg.blobs {
        let path = dir.join(&b.file_name);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("writing {}", path.display()))?;
        f.write_all(b.contents.as_bytes())?;
        out.push((b.data_key, path.to_string_lossy().into_owned()));
    }
    Ok(out)
}

pub fn random_token() -> Result<String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .context("reading /dev/urandom")?;
    Ok(token_from_bytes(&b))
}

impl NetCtl {
    pub fn new(
        backend: Backend,
        confirm_window: Duration,
        portal_file: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(NetCtl {
            backend,
            portal_file,
            portal: Mutex::new(None),
            changes: tokio::sync::Mutex::new(ChangeManager::new(confirm_window)),
            supervisor: Mutex::new(Supervisor::new(Policy::default(), Instant::now())),
            observed: Mutex::new(Observed::default()),
            persistent: Mutex::new(Persistent::default()),
        })
    }

    /// Startup: an unconfirmed change from a previous run must not survive.
    pub async fn startup(&self) {
        if let Backend::Nm { state_dir, .. } = &self.backend {
            let mut p = self.persistent.lock().unwrap();
            if let Ok(t) = std::fs::read_to_string(state_dir.join(SETTINGS_FILE)) {
                match serde_json::from_str(&t) {
                    Ok(s) => p.settings = s,
                    Err(e) => tracing::warn!("ignoring unreadable network settings: {e}"),
                }
            }
            if let Ok(t) = std::fs::read_to_string(state_dir.join(KILL_SWITCH_FILE)) {
                p.kill = KillSwitch::from_lines(&t);
                if p.kill.holding() {
                    tracing::info!(armed = ?p.kill.armed, "VPN kill switch holding from before");
                }
            }
        }
        // A sign-in session never outlives the helper.
        self.remove_portal_file();
        self.apply_firewall();
        if let Backend::Nm { .. } = self.backend {
            match nm::harden_usb_shared().await {
                Ok(_) => {}
                Err(e) => tracing::warn!("could not check the USB link's IPv6 setting: {e:#}"),
            }
            match nm::rollback_stale_checkpoints().await {
                Ok(0) => {}
                Ok(n) => {
                    tracing::warn!("rolled back {n} unconfirmed change(s) from a previous run")
                }
                Err(e) => tracing::warn!("could not check for stale checkpoints: {e:#}"),
            }
        }
    }

    /// Runs forever: observe, decide, act, and roll back expired changes.
    pub async fn run(self: Arc<Self>) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(e) = self.tick(Instant::now()).await {
                tracing::debug!("network tick: {e:#}");
            }
        }
    }

    pub async fn tick(&self, now: Instant) -> Result<()> {
        self.expire(now).await;
        self.zerotier_guard().await;
        let (links, usb, vpn) = self.observe().await?;
        let decision = self.supervisor.lock().unwrap().evaluate(now, &links);
        for (iface, metric) in &decision.metric_changes {
            if let Err(e) = self.set_route_metric(iface, *metric).await {
                tracing::warn!("could not set route metric of {iface}: {e:#}");
                self.supervisor.lock().unwrap().reset_metrics();
            }
        }
        if self.persistent.lock().unwrap().kill.observe(&vpn) {
            tracing::info!("VPN kill switch armed for a full-tunnel VPN");
            self.save_kill_switch();
        }
        let plan = address::plan(&usb);
        if let Some((addr, prefix)) = plan.add_alias {
            tracing::info!(%addr, "adding stable dashboard address to {}", usb.interface);
            if let Err(e) = self.add_address(&usb.interface, addr, prefix).await {
                tracing::warn!("could not add {addr} to {}: {e:#}", usb.interface);
            }
        }
        {
            let mut o = self.observed.lock().unwrap();
            o.decision = Some(decision);
            o.plan = Some(plan);
            o.vpn = vpn;
            o.usb_interface = Some(usb.interface.clone());
        }
        self.portal_tick(now);
        self.apply_firewall();
        Ok(())
    }

    // ------------------------------------------------------------------ captive portals

    /// Opens a sign-in session for the network behind a captive portal (or renews it).
    async fn portal_open(&self) -> Result<PortalSignIn> {
        let (iface, network, dashboard) = {
            let o = self.observed.lock().unwrap();
            let d = o.decision.as_ref();
            let iface = d
                .and_then(|d| d.captive_portal.clone())
                .ok_or_else(|| anyhow!("no network is asking for a sign-in right now"))?;
            let network = d
                .and_then(|d| d.uplinks.iter().find(|u| u.interface == iface))
                .and_then(|u| u.name.clone());
            let dashboard = o.plan.as_ref().and_then(|p| p.dashboard);
            (iface, network, dashboard)
        };
        let dashboard = dashboard.ok_or_else(|| {
            anyhow!("the sign-in page opens over the USB cable, and it isn't connected")
        })?;
        let (local_addresses, dns) = match &self.backend {
            Backend::Mock(_) => (
                vec![std::net::Ipv4Addr::new(192, 168, 1, 42)],
                vec![std::net::Ipv4Addr::new(192, 168, 1, 1)],
            ),
            Backend::Nm { .. } => nm::portal_facts(&iface).await?,
        };
        let mut refused: Vec<String> = self
            .protected_prefixes()
            .iter()
            .map(|c| c.to_string())
            .collect();
        // Tailscale's addresses: never reachable through a hotel network anyway.
        refused.push("100.64.0.0/10".into());
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let session = PortalSession {
            interface: iface.clone(),
            network,
            local_addresses,
            dns,
            refused,
            expires_at: now_unix + portal::SESSION_TTL.as_secs(),
        };
        if let Some(path) = &self.portal_file {
            write_public(path, &serde_json::to_string_pretty(&session)?)?;
        }
        let url = format!("http://{dashboard}:{}/", portal::PROXY_PORT);
        let now = Instant::now();
        tracing::info!(interface = %iface, "captive portal sign-in opened");
        *self.portal.lock().unwrap() = Some(PortalState {
            session,
            url: url.clone(),
            opened: now,
            expires: now + portal::SESSION_TTL,
            last_check: None,
        });
        Ok(PortalSignIn {
            url,
            expires_in_secs: portal::SESSION_TTL.as_secs(),
        })
    }

    fn portal_close(&self, why: &str) {
        if self.portal.lock().unwrap().take().is_some() {
            tracing::info!("captive portal sign-in closed: {why}");
        }
        self.remove_portal_file();
    }

    fn remove_portal_file(&self) {
        if let Some(path) = &self.portal_file {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("could not remove {}: {e}", path.display()),
            }
        }
    }

    /// Ends a session that expired or whose network let the Pi through, and keeps asking
    /// NetworkManager to re-check while one is open.
    fn portal_tick(&self, now: Instant) {
        let still_portal = |iface: &str| {
            self.observed
                .lock()
                .unwrap()
                .decision
                .as_ref()
                .and_then(|d| d.captive_portal.as_deref())
                == Some(iface)
        };
        let (iface, opened, check) = {
            let mut g = self.portal.lock().unwrap();
            let Some(st) = g.as_mut() else { return };
            let check = st
                .last_check
                .is_none_or(|t| now.duration_since(t) >= PORTAL_CHECK_EVERY);
            if check {
                st.last_check = Some(now);
            }
            if now >= st.expires {
                drop(g);
                self.portal_close("it timed out");
                return;
            }
            (st.session.interface.clone(), st.opened, check)
        };
        if !still_portal(&iface) {
            self.portal_close("the network no longer asks for a sign-in");
            return;
        }
        match &self.backend {
            Backend::Mock(m) => {
                if now.duration_since(opened) >= MOCK_SIGN_IN_AFTER {
                    m.with(|s| {
                        if let Some(l) = s.links.iter_mut().find(|l| l.interface == iface) {
                            l.connectivity = sidecar_proto::Connectivity::Full;
                        }
                    });
                }
            }
            Backend::Nm { .. } if check => {
                tokio::spawn(async {
                    if let Err(e) = nm::check_connectivity().await {
                        tracing::debug!("connectivity re-check: {e:#}");
                    }
                });
            }
            Backend::Nm { .. } => {}
        }
    }

    fn save_kill_switch(&self) {
        if let Backend::Nm { state_dir, .. } = &self.backend {
            let text = self.persistent.lock().unwrap().kill.to_lines();
            if let Err(e) = write_private(&state_dir.join(KILL_SWITCH_FILE), &text) {
                tracing::error!("could not save the kill switch state: {e:#}");
            }
        }
    }

    fn save_settings(&self) -> Result<()> {
        if let Backend::Nm { state_dir, .. } = &self.backend {
            let text = serde_json::to_string(&self.persistent.lock().unwrap().settings)?;
            write_private(&state_dir.join(SETTINGS_FILE), &text)?;
        }
        Ok(())
    }

    /// Renders the firewall and hands it to `nft` (through the path unit) if it changed.
    fn apply_firewall(&self) {
        let usb_interface = self
            .observed
            .lock()
            .unwrap()
            .usb_interface
            .clone()
            .unwrap_or_else(|| nm::USB_IFACE.into());
        let mut p = self.persistent.lock().unwrap();
        let holding = p.settings.kill_switch && p.kill.holding();
        let (cgroups, cg_key) = match (&self.backend, holding) {
            (Backend::Nm { .. }, true) => daemon_cgroups(),
            (Backend::Mock(_), true) => (vec![VPN_DAEMON_CGROUPS[0].to_string()], String::new()),
            (_, false) => (Vec::new(), String::new()),
        };
        // The proxy's rules need its cgroup to exist; until then (a second or so after the
        // session opens) it's left out and the next tick adds it.
        let portal_iface = self
            .portal
            .lock()
            .unwrap()
            .as_ref()
            .map(|st| st.session.interface.clone());
        let (portal, portal_key) = match (&self.backend, portal_iface) {
            (Backend::Nm { .. }, Some(iface)) => {
                use std::os::unix::fs::MetadataExt;
                match std::fs::metadata(
                    std::path::Path::new("/sys/fs/cgroup").join(portal::PROXY_CGROUP),
                ) {
                    Ok(m) => (Some(iface), format!("portal={};", m.ino())),
                    Err(_) => (None, String::new()),
                }
            }
            (Backend::Mock(_), iface) => (iface, String::new()),
            (_, None) => (None, String::new()),
        };
        let plan = FirewallPlan {
            usb_interface,
            dashboard_on_networks: p.settings.dashboard_on_networks,
            kill_switch: holding.then_some(cgroups),
            portal,
        };
        let text = plan.render();
        let key = format!("{cg_key}{portal_key}\n{text}");
        if p.firewall_key.as_deref() == Some(key.as_str()) {
            return;
        }
        if let Backend::Nm { state_dir, .. } = &self.backend {
            if let Err(e) = write_private(&state_dir.join(FIREWALL_FILE), &text) {
                tracing::error!("could not write the firewall rules: {e:#}");
                return;
            }
            tracing::info!(
                kill_switch = holding,
                dashboard_on_networks = plan.dashboard_on_networks,
                "firewall rules updated"
            );
        }
        p.firewall_key = Some(key);
        p.firewall = text;
    }

    async fn expire(&self, now: Instant) {
        // Don't wait behind a change in progress; the next tick will catch it.
        let Ok(mut changes) = self.changes.try_lock() else {
            return;
        };
        if let Some((id, snap)) = changes.take_expired(now) {
            tracing::warn!(id, "change not confirmed in time, rolling back");
            if let Err(e) = self.restore(snap).await {
                tracing::error!(id, "rollback failed: {e:#}");
            }
        }
    }

    async fn observe(&self) -> Result<(Vec<LinkObservation>, UsbObservation, Vec<VpnProfileInfo>)> {
        match &self.backend {
            Backend::Mock(m) => {
                let s = m.snapshot();
                Ok((s.links, s.usb, m.vpn_profiles()))
            }
            Backend::Nm {
                tailscale_socket,
                netbird_socket,
                zerotier_home,
                ..
            } => {
                let o = nm::observe().await?;
                let mut vpn = o.vpn;
                if let Ok(st) = netbird::status(netbird_socket).await {
                    vpn.insert(
                        0,
                        VpnProfileInfo {
                            name: "netbird".into(),
                            kind: VpnKind::Netbird,
                            active: netbird::is_up(&st),
                            full_tunnel: false,
                            detail: None,
                        },
                    );
                }
                if let Ok(p) = tsctl::prefs(tailscale_socket).await {
                    vpn.insert(
                        0,
                        VpnProfileInfo {
                            name: "tailscale".into(),
                            kind: VpnKind::Tailscale,
                            active: p.want_running,
                            full_tunnel: !p.exit_node_id.is_empty() || !p.exit_node_ip.is_empty(),
                            detail: vpn::tailscale_detail(&p),
                        },
                    );
                }
                if let Ok(nets) = zerotier::networks(zerotier_home).await {
                    let node = if nets.iter().any(|n| !n.connected()) {
                        zerotier::node_address(zerotier_home).await.ok()
                    } else {
                        None
                    };
                    vpn.extend(nets.iter().map(|n| VpnProfileInfo {
                        name: n.id.clone(),
                        kind: VpnKind::Zerotier,
                        active: n.connected(),
                        full_tunnel: n.allow_default,
                        detail: Some(n.detail(node.as_deref())),
                    }));
                }
                Ok((o.links, o.usb, vpn))
            }
        }
    }

    async fn set_route_metric(&self, iface: &str, metric: u32) -> Result<()> {
        match &self.backend {
            Backend::Mock(m) => {
                m.with(|s| {
                    s.metrics.retain(|(i, _)| i != iface);
                    s.metrics.push((iface.into(), metric));
                });
                Ok(())
            }
            Backend::Nm { .. } => nm::set_route_metric(iface, metric).await,
        }
    }

    async fn add_address(&self, iface: &str, addr: std::net::Ipv4Addr, prefix: u8) -> Result<()> {
        match &self.backend {
            Backend::Mock(m) => {
                m.with(|s| {
                    if s.usb.interface == iface {
                        s.usb.addresses.push((addr, prefix));
                    }
                });
                Ok(())
            }
            Backend::Nm { .. } => nm::add_address(iface, addr, prefix).await,
        }
    }

    // ------------------------------------------------------------------ snapshots

    async fn snapshot_network(&self, window: Duration) -> Result<Snapshot> {
        match &self.backend {
            Backend::Mock(m) => Ok(Snapshot::Mock(Box::new(m.snapshot()))),
            Backend::Nm { .. } => Ok(Snapshot::Nm(
                nm::checkpoint_create(window + BACKSTOP_MARGIN).await?,
            )),
        }
    }

    async fn snapshot_tailscale(&self, patch: &Value) -> Result<Snapshot> {
        match &self.backend {
            Backend::Mock(m) => Ok(Snapshot::Mock(Box::new(m.snapshot()))),
            Backend::Nm {
                tailscale_socket, ..
            } => {
                let before = tsctl::prefs(tailscale_socket).await?;
                Ok(Snapshot::Tailscale(vpn::tailscale_prefs_undo(
                    &before, patch,
                )))
            }
        }
    }

    async fn restore(&self, snap: Snapshot) -> Result<()> {
        match (snap, &self.backend) {
            (Snapshot::Mock(s), Backend::Mock(m)) => {
                m.restore(*s);
                Ok(())
            }
            (Snapshot::Nm(cp), Backend::Nm { .. }) => nm::checkpoint_rollback(&cp).await,
            (
                Snapshot::Tailscale(undo),
                Backend::Nm {
                    tailscale_socket, ..
                },
            ) => tsctl::patch_prefs(tailscale_socket, &undo).await,
            (Snapshot::Netbird(was_up), Backend::Nm { netbird_socket, .. }) => {
                if was_up {
                    netbird::up(netbird_socket).await
                } else {
                    netbird::down(netbird_socket).await
                }
            }
            (Snapshot::Settings(prev), _) => {
                self.persistent.lock().unwrap().settings = prev;
                let saved = self.save_settings();
                self.apply_firewall();
                saved
            }
            (Snapshot::Zerotier { id, before }, Backend::Nm { zerotier_home, .. }) => {
                match before {
                    Some(allow_default) => zerotier::join(zerotier_home, &id, allow_default).await,
                    None => zerotier::leave(zerotier_home, &id).await,
                }
            }
            _ => Err(anyhow!("snapshot does not match the backend")),
        }
    }

    async fn commit(&self, snap: Snapshot) -> Result<()> {
        match snap {
            Snapshot::Nm(cp) => nm::checkpoint_destroy(&cp).await,
            Snapshot::Tailscale(_)
            | Snapshot::Netbird(_)
            | Snapshot::Zerotier { .. }
            | Snapshot::Settings(_)
            | Snapshot::Mock(_) => Ok(()),
        }
    }

    /// Finishes a change: rolls back at once if applying failed, else registers it.
    async fn finish(
        &self,
        changes: &mut ChangeManager<Snapshot>,
        description: String,
        snap: Snapshot,
        applied: Result<()>,
    ) -> Result<PendingChange> {
        if let Err(e) = applied {
            if let Err(re) = self.restore(snap).await {
                tracing::error!("rollback after failed change also failed: {re:#}");
            }
            return Err(e);
        }
        let token = match random_token() {
            Ok(t) => t,
            Err(e) => {
                let _ = self.restore(snap).await;
                return Err(e);
            }
        };
        match changes.register(Instant::now(), description, token, snap) {
            Ok(p) => Ok(p),
            Err((e, snap)) => {
                let _ = self.restore(snap).await;
                Err(user_error(e))
            }
        }
    }

    // ------------------------------------------------------------------ actions

    /// Re-reads the VPN list so status shows a profile change at once, not on the next tick.
    async fn refresh_vpn(&self) {
        if let Ok((_, _, vpn)) = self.observe().await {
            self.observed.lock().unwrap().vpn = vpn;
        }
    }

    /// Handles the networking requests. Returns `None` for requests it doesn't own.
    pub async fn perform(&self, req: &Request) -> Option<Response> {
        let changes_vpn = matches!(
            req,
            Request::WireguardImport { .. }
                | Request::OpenvpnImport { .. }
                | Request::VpnActivate { .. }
                | Request::VpnDeactivate { .. }
                | Request::VpnDelete { .. }
                | Request::NetbirdUp { .. }
                | Request::TailscaleUp { .. }
                | Request::ZerotierJoin { .. }
                | Request::ZerotierLeave { .. }
                | Request::TailscaleDown
                | Request::TailscaleSetPrefs { .. }
                | Request::NetSettingsSet { .. }
                | Request::ConfirmChange { .. }
                | Request::RollbackChange { .. }
        );
        let disarm: Option<&str> = match req {
            Request::VpnDeactivate { name } | Request::VpnDelete { name } => Some(name),
            Request::TailscaleDown => Some("tailscale"),
            Request::TailscaleSetPrefs {
                exit_node: ExitNodeChoice::Clear,
                ..
            } => Some("tailscale"),
            Request::ZerotierLeave { network_id }
            | Request::ZerotierJoin {
                network_id,
                allow_default: false,
            } => Some(network_id),
            _ => None,
        };
        let response = self.perform_inner(req).await;
        if let (Some(name), Some(r)) = (disarm, &response) {
            if !matches!(r, Response::Error { .. })
                && self.persistent.lock().unwrap().kill.disarm(name)
            {
                tracing::info!(
                    name,
                    "VPN kill switch released: the user turned the VPN off"
                );
                self.save_kill_switch();
            }
        }
        if changes_vpn {
            self.refresh_vpn().await;
            // A rollback can bring a full-tunnel VPN back; arm for it at once.
            let vpn = self.observed.lock().unwrap().vpn.clone();
            if self.persistent.lock().unwrap().kill.observe(&vpn) {
                self.save_kill_switch();
            }
        }
        if disarm.is_some()
            || changes_vpn
            || matches!(
                req,
                Request::NetSettingsSet { .. } | Request::PortalSignIn { .. }
            )
        {
            self.apply_firewall();
        }
        response
    }

    async fn perform_inner(&self, req: &Request) -> Option<Response> {
        let result = match req {
            Request::NetworkStatus => self
                .status()
                .await
                .map(|s| Response::NetworkStatus(Box::new(s))),
            Request::WifiConnect { ssid, passphrase } => self
                .wifi_connect(ssid, passphrase.as_deref())
                .await
                .map(Response::ChangePending),
            Request::ConfirmChange { id, token } => self.confirm(*id, token).await,
            Request::RollbackChange { id } => self.rollback(*id).await,
            Request::TailscaleUp {
                login_server,
                auth_key,
            } => {
                self.tailscale_up(login_server.as_deref(), auth_key.as_deref())
                    .await
            }
            Request::ZerotierJoin {
                network_id,
                allow_default,
            } => self
                .zerotier_join(network_id, *allow_default)
                .await
                .map(Response::ChangePending),
            Request::NetSettingsSet {
                dashboard_on_networks,
                kill_switch,
            } => self
                .net_settings_set(*dashboard_on_networks, *kill_switch)
                .await
                .map(Response::ChangePending),
            Request::ZerotierLeave { network_id } => self
                .zerotier_leave(network_id)
                .await
                .map(Response::ChangePending),
            Request::TailscaleDown => self
                .tailscale_change(
                    "Tailscale: turn off".into(),
                    tsctl::want_running_patch(false),
                )
                .await
                .map(Response::ChangePending),
            Request::TailscaleSetPrefs {
                accept_routes,
                exit_node,
            } => self
                .tailscale_set_prefs(*accept_routes, exit_node)
                .await
                .map(Response::ChangePending),
            Request::WireguardImport { name, config } => self
                .wireguard_import(name, config)
                .await
                .map(|()| Response::Done),
            Request::VpnActivate { name } => self
                .vpn_set_active(name, true)
                .await
                .map(Response::ChangePending),
            Request::VpnDeactivate { name } => self
                .vpn_set_active(name, false)
                .await
                .map(Response::ChangePending),
            Request::VpnDelete { name } => self.vpn_delete(name).await.map(|()| Response::Done),
            Request::OpenvpnImport {
                name,
                config,
                username,
                password,
            } => self
                .openvpn_import(name, config, username.as_deref(), password.as_deref())
                .await
                .map(|()| Response::Done),
            Request::NetbirdUp {
                setup_key,
                management_url,
            } => {
                self.netbird_up(setup_key.as_deref(), management_url.as_deref())
                    .await
            }
            Request::PortalSignIn { open: true } => {
                self.portal_open().await.map(Response::PortalSignIn)
            }
            Request::PortalSignIn { open: false } => {
                self.portal_close("stopped from the dashboard");
                Ok(Response::Done)
            }
            Request::WifiList { .. } | Request::TailscaleStatus => match &self.backend {
                // Keep the mock's sample answers consistent with the simulated network.
                Backend::Mock(m) => Ok(m.adjust(crate::mock::perform(req.clone()))),
                Backend::Nm { .. } => return None,
            },
            // Not networking: main.rs handles these.
            Request::SetupStatus
            | Request::WifiRadio
            | Request::WifiCountrySet { .. }
            | Request::SetInitialUser { .. }
            | Request::EndSignInSessions
            | Request::SetClockFromHost { .. }
            | Request::PowerStatus
            | Request::UpdateStatus
            | Request::UpdateCheck
            | Request::UpdateInstall
            | Request::UpdateAutoCheck { .. }
            | Request::PowerOff
            | Request::Reboot
            | Request::Sleep
            | Request::Wake
            | Request::Rescue { .. }
            | Request::RescueStatus
            | Request::RescueSettings { .. }
            | Request::BluetoothPairing { .. }
            | Request::BluetoothForget { .. }
            | Request::UsbDrives
            | Request::UsbDriveOpen { .. }
            | Request::UsbDriveEject { .. } => return None,
        };
        Some(result.unwrap_or_else(|e| {
            tracing::warn!("network action failed: {e:#}");
            Response::error(format!("{e:#}"))
        }))
    }

    pub async fn status(&self) -> Result<NetworkSummary> {
        let mut summary = match &self.backend {
            Backend::Mock(m) => m.summary(),
            Backend::Nm { .. } => network::status().await?,
        };
        let now = Instant::now();
        summary.pending_change = match self.changes.try_lock() {
            Ok(c) => c.current(now),
            // A change is being applied right now.
            Err(_) => Some(PendingChange {
                id: 0,
                token: None,
                description: "applying a change".into(),
                rollback_in_secs: 0,
            }),
        };
        let o = self.observed.lock().unwrap();
        if let Some(d) = &o.decision {
            summary.uplinks = d.uplinks.clone();
            summary.setup_needed = d.setup_needed;
            summary.captive_portal = d.captive_portal.clone();
            summary.portal = d.captive_portal.as_ref().map(|iface| {
                let sign_in = self.portal.lock().unwrap().as_ref().and_then(|st| {
                    (&st.session.interface == iface).then(|| PortalSignIn {
                        url: st.url.clone(),
                        expires_in_secs: st.expires.saturating_duration_since(now).as_secs(),
                    })
                });
                CaptivePortal {
                    interface: iface.clone(),
                    network: d
                        .uplinks
                        .iter()
                        .find(|u| &u.interface == iface)
                        .and_then(|u| u.name.clone()),
                    sign_in,
                }
            });
            if summary.primary.is_none() {
                summary.primary = d.active.clone();
            }
        }
        if let Some(p) = &o.plan {
            summary.usb = Some(UsbLink {
                interface: nm::USB_IFACE.into(),
                mode: p.mode.clone(),
                dashboard_address: p.dashboard.map(|a| a.to_string()),
            });
        }
        summary.vpn = o.vpn.clone();
        let p = self.persistent.lock().unwrap();
        summary.settings = Some(p.settings.clone());
        if p.settings.kill_switch && p.kill.holding() {
            summary.kill_switch = Some(KillSwitchState {
                armed_for: p.kill.armed.iter().cloned().collect(),
                blocking: p.kill.blocking(&o.vpn),
            });
        }
        Ok(summary)
    }

    async fn wifi_connect(&self, ssid: &str, passphrase: Option<&str>) -> Result<PendingChange> {
        let mut changes = self.changes.lock().await;
        changes.check_free().map_err(user_error)?;
        let snap = self.snapshot_network(changes.window()).await?;
        let applied = match &self.backend {
            Backend::Mock(m) => m.wifi_connect(ssid, passphrase),
            Backend::Nm { .. } => network::wifi_connect(ssid, passphrase).await,
        };
        self.finish(
            &mut changes,
            format!("Join Wi-Fi \"{ssid}\""),
            snap,
            applied,
        )
        .await
    }

    async fn confirm(&self, id: u64, token: &str) -> Result<Response> {
        let mut changes = self.changes.lock().await;
        let snap = changes
            .confirm(Instant::now(), id, token)
            .map_err(user_error)?;
        self.commit(snap).await?;
        tracing::info!(id, "change confirmed");
        Ok(Response::ChangeConfirmed { id })
    }

    async fn rollback(&self, id: u64) -> Result<Response> {
        let mut changes = self.changes.lock().await;
        let snap = changes.cancel(id).map_err(user_error)?;
        self.restore(snap).await?;
        tracing::info!(id, "change rolled back on request");
        Ok(Response::ChangeRolledBack { id })
    }

    /// Turns Tailscale on, optionally on a Headscale server and with an auth key. Switching
    /// servers signs out of the old one, so this is not a pending change: there is nothing
    /// to roll back to without signing in again.
    async fn tailscale_up(
        &self,
        login_server: Option<&str>,
        auth_key: Option<&str>,
    ) -> Result<Response> {
        let _changes = self.changes.lock().await;
        match &self.backend {
            Backend::Mock(m) => {
                let (backend_state, auth_url) = m.tailscale_up(login_server, auth_key);
                Ok(Response::TailscaleLogin {
                    backend_state,
                    auth_url,
                })
            }
            Backend::Nm {
                tailscale_socket, ..
            } => {
                if let Some(url) = login_server {
                    tracing::info!(login_server = url, "Tailscale: switching control server");
                }
                let (backend_state, auth_url) =
                    tsctl::up(tailscale_socket, login_server, auth_key).await?;
                Ok(Response::TailscaleLogin {
                    backend_state,
                    auth_url,
                })
            }
        }
    }

    async fn tailscale_set_prefs(
        &self,
        accept_routes: Option<bool>,
        exit_node: &ExitNodeChoice,
    ) -> Result<PendingChange> {
        let patch = vpn::tailscale_prefs_patch(accept_routes, exit_node)
            .map_err(user_error)?
            .ok_or_else(|| anyhow!("nothing to change"))?;
        let desc = vpn::describe_tailscale_change(accept_routes, exit_node);
        self.tailscale_change(desc, patch).await
    }

    async fn tailscale_change(&self, description: String, patch: Value) -> Result<PendingChange> {
        let mut changes = self.changes.lock().await;
        changes.check_free().map_err(user_error)?;
        let snap = self.snapshot_tailscale(&patch).await?;
        let applied = match &self.backend {
            Backend::Mock(m) => {
                m.tailscale_patch(&patch);
                Ok(())
            }
            Backend::Nm {
                tailscale_socket, ..
            } => tsctl::patch_prefs(tailscale_socket, &patch).await,
        };
        self.finish(&mut changes, description, snap, applied).await
    }

    /// Prefixes a tunnel must not capture: the USB link's subnets, so the browser keeps the
    /// dashboard.
    fn protected_prefixes(&self) -> Vec<Cidr> {
        let mut v: Vec<Cidr> =
            vec![
                format!("{}/{}", address::SHARED_ADDRESS, address::SHARED_PREFIX)
                    .parse()
                    .unwrap(),
            ];
        if let Some(p) = &self.observed.lock().unwrap().plan {
            if let sidecar_proto::UsbMode::Client { lease, .. } = &p.mode {
                if let Ok(c) = lease.parse() {
                    v.push(c);
                }
            }
        }
        v
    }

    async fn wireguard_import(&self, name: &str, config: &str) -> Result<()> {
        if name == "tailscale" {
            return Err(anyhow!("that name is reserved"));
        }
        vpn::check_profile_name(name).map_err(user_error)?;
        let cfg = vpn::parse_wireguard(config, &self.protected_prefixes()).map_err(user_error)?;
        match &self.backend {
            Backend::Mock(m) => m.profile_add(name, VpnKind::Wireguard, cfg.full_tunnel()),
            Backend::Nm { .. } => nm::wireguard_add(name, &cfg).await,
        }
    }

    async fn vpn_set_active(&self, name: &str, up: bool) -> Result<PendingChange> {
        if name == "netbird" {
            return self.netbird_change(up).await;
        }
        if self.is_zerotier(name) {
            return if up {
                self.zerotier_join(name, false).await
            } else {
                self.zerotier_leave(name).await
            };
        }
        if name == "tailscale" {
            if up {
                // Turning on is a pending change too: the user may have an exit node set.
                return self
                    .tailscale_change("Tailscale: turn on".into(), tsctl::want_running_patch(true))
                    .await;
            }
            return self
                .tailscale_change(
                    "Tailscale: turn off".into(),
                    tsctl::want_running_patch(false),
                )
                .await;
        }
        let mut changes = self.changes.lock().await;
        changes.check_free().map_err(user_error)?;
        let snap = self.snapshot_network(changes.window()).await?;
        let applied = match &self.backend {
            Backend::Mock(m) => m.profile_set_active(name, up),
            Backend::Nm { .. } => nm::profile_set_active(name, up).await,
        };
        let verb = if up { "Start" } else { "Stop" };
        self.finish(
            &mut changes,
            format!("{verb} VPN \"{name}\""),
            snap,
            applied,
        )
        .await
    }

    async fn vpn_delete(&self, name: &str) -> Result<()> {
        if sidecar_proto::BUILTIN_VPN_NAMES.contains(&name) {
            return Err(anyhow!("{name} can't be deleted here; turn it off instead"));
        }
        if self.is_zerotier(name) {
            return Err(anyhow!("leave ZeroTier network {name} instead"));
        }
        let active = self
            .observed
            .lock()
            .unwrap()
            .vpn
            .iter()
            .any(|p| p.name == name && p.active);
        if active {
            return Err(anyhow!("stop \"{name}\" before deleting it"));
        }
        match &self.backend {
            Backend::Mock(m) => m.profile_delete(name),
            Backend::Nm { state_dir, .. } => {
                if nm::profile_delete(name).await? {
                    let dir = openvpn_dir(state_dir, name);
                    if let Err(e) = std::fs::remove_dir_all(&dir) {
                        tracing::warn!("could not remove {}: {e}", dir.display());
                    }
                }
                Ok(())
            }
        }
    }

    async fn openvpn_import(
        &self,
        name: &str,
        config: &str,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<()> {
        if sidecar_proto::BUILTIN_VPN_NAMES.contains(&name) {
            return Err(anyhow!("that name is reserved"));
        }
        vpn::check_profile_name(name).map_err(user_error)?;
        let cfg = openvpn::parse_openvpn(config, &self.protected_prefixes()).map_err(user_error)?;
        if cfg.needs_password && (username.is_none() || password.is_none()) {
            return Err(anyhow!(
                "this VPN signs in with a username and password; enter both"
            ));
        }
        if !cfg.ignored.is_empty() {
            tracing::info!(name, ignored = ?cfg.ignored, "skipped OpenVPN options NetworkManager has no equivalent for");
        }
        match &self.backend {
            Backend::Mock(m) => m.profile_add(name, VpnKind::Openvpn, cfg.full_tunnel),
            Backend::Nm { state_dir, .. } => {
                let dir = openvpn_dir(state_dir, name);
                let files = write_blobs(&dir, &cfg)?;
                let added = nm::openvpn_add(name, &cfg, &files, username, password).await;
                if added.is_err() {
                    let _ = std::fs::remove_dir_all(&dir);
                }
                added
            }
        }
    }

    async fn net_settings_set(
        &self,
        dashboard_on_networks: Option<bool>,
        kill_switch: Option<bool>,
    ) -> Result<PendingChange> {
        let mut changes = self.changes.lock().await;
        changes.check_free().map_err(user_error)?;
        let before = self.persistent.lock().unwrap().settings.clone();
        let mut after = before.clone();
        let mut parts = Vec::new();
        if let Some(v) = dashboard_on_networks.filter(|v| *v != before.dashboard_on_networks) {
            after.dashboard_on_networks = v;
            parts.push(if v {
                "dashboard also answers on Wi-Fi and other networks"
            } else {
                "dashboard answers only over USB and Tailscale"
            });
        }
        if let Some(v) = kill_switch.filter(|v| *v != before.kill_switch) {
            after.kill_switch = v;
            parts.push(if v {
                "VPN kill switch on"
            } else {
                "VPN kill switch off"
            });
        }
        if parts.is_empty() {
            return Err(anyhow!("nothing to change"));
        }
        self.persistent.lock().unwrap().settings = after;
        let applied = self.save_settings();
        self.apply_firewall();
        let mut desc = parts.join(", ");
        desc[..1].make_ascii_uppercase();
        self.finish(&mut changes, desc, Snapshot::Settings(before), applied)
            .await
    }

    fn is_zerotier(&self, name: &str) -> bool {
        self.observed
            .lock()
            .unwrap()
            .vpn
            .iter()
            .any(|p| p.name == name && p.kind == VpnKind::Zerotier)
    }

    async fn zerotier_get(&self, id: &str) -> Result<Option<ZtNetwork>> {
        match &self.backend {
            Backend::Mock(m) => Ok(m.with(|s| s.zerotier.iter().find(|n| n.id == id).cloned())),
            Backend::Nm { zerotier_home, .. } => zerotier::network(zerotier_home, id).await,
        }
    }

    async fn zerotier_node(&self) -> Option<String> {
        match &self.backend {
            Backend::Mock(_) => Some(MockNet::ZT_ADDRESS.into()),
            Backend::Nm { zerotier_home, .. } => zerotier::node_address(zerotier_home).await.ok(),
        }
    }

    /// Joins a ZeroTier network as a pending change. The controller decides addresses and
    /// routes, so they are checked after joining: a route over the USB link means leaving
    /// again at once.
    async fn zerotier_join(&self, id: &str, allow_default: bool) -> Result<PendingChange> {
        let mut changes = self.changes.lock().await;
        changes.check_free().map_err(user_error)?;
        let before = self.zerotier_get(id).await?.map(|n| n.allow_default);
        let (snap, applied) = match &self.backend {
            Backend::Mock(m) => {
                let snap = Snapshot::Mock(Box::new(m.snapshot()));
                m.zerotier_join(id, allow_default);
                (snap, Ok(()))
            }
            Backend::Nm { zerotier_home, .. } => (
                Snapshot::Zerotier {
                    id: id.into(),
                    before,
                },
                zerotier::join(zerotier_home, id, allow_default).await,
            ),
        };
        let applied = match applied {
            Ok(()) => self.zerotier_wait_and_check(id).await,
            Err(e) => Err(e),
        };
        let net = match applied {
            Ok(n) => n,
            Err(e) => {
                if let Err(re) = self.restore(snap).await {
                    tracing::error!("leaving ZeroTier network after a failed join failed: {re:#}");
                }
                return Err(e);
            }
        };
        let mut desc = format!("Join ZeroTier network {id}");
        if allow_default {
            desc.push_str(" and send all traffic through it");
        }
        if net.as_ref().is_some_and(|n| n.status == "ACCESS_DENIED") {
            if let Some(node) = self.zerotier_node().await {
                desc.push_str(&format!(
                    ". Waiting for approval: authorize device {node} in the network's admin page"
                ));
            }
        }
        self.finish(&mut changes, desc, snap, Ok(())).await
    }

    /// Waits briefly for the network's configuration, then refuses one that takes the USB link.
    async fn zerotier_wait_and_check(&self, id: &str) -> Result<Option<ZtNetwork>> {
        let mock = matches!(self.backend, Backend::Mock(_));
        let mut net = None;
        for _ in 0..if mock { 1 } else { 16 } {
            net = self.zerotier_get(id).await?;
            if net
                .as_ref()
                .is_some_and(|n| n.status != "REQUESTING_CONFIGURATION")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if let Some(n) = &net {
            if let Some((route, usb)) = n.conflict(&self.protected_prefixes()) {
                return Err(anyhow!(
                    "ZeroTier network {id} routes {route}, which covers the USB link to this \
                     computer ({usb}). Sidecar left the network so the dashboard stays reachable."
                ));
            }
            if n.status == "NOT_FOUND" {
                return Err(anyhow!("ZeroTier network {id} doesn't exist"));
            }
        }
        Ok(net)
    }

    async fn zerotier_leave(&self, id: &str) -> Result<PendingChange> {
        let mut changes = self.changes.lock().await;
        changes.check_free().map_err(user_error)?;
        let Some(net) = self.zerotier_get(id).await? else {
            return Err(anyhow!("not a member of ZeroTier network {id}"));
        };
        let (snap, applied) = match &self.backend {
            Backend::Mock(m) => (Snapshot::Mock(Box::new(m.snapshot())), m.zerotier_leave(id)),
            Backend::Nm { zerotier_home, .. } => (
                Snapshot::Zerotier {
                    id: id.into(),
                    before: Some(net.allow_default),
                },
                zerotier::leave(zerotier_home, id).await,
            ),
        };
        self.finish(
            &mut changes,
            format!("Leave ZeroTier network {id}"),
            snap,
            applied,
        )
        .await
    }

    /// A network approved later can still be handed a route over the USB link; leave it.
    async fn zerotier_guard(&self) {
        let protected = self.protected_prefixes();
        let nets = match &self.backend {
            Backend::Mock(m) => m.with(|s| s.zerotier.clone()),
            Backend::Nm { zerotier_home, .. } => {
                if !zerotier_home.join("authtoken.secret").exists() {
                    return;
                }
                zerotier::networks(zerotier_home).await.unwrap_or_default()
            }
        };
        for n in nets {
            if let Some((route, usb)) = n.conflict(&protected) {
                tracing::warn!(id = %n.id, %route, %usb, "ZeroTier route covers the USB link; leaving");
                let left = match &self.backend {
                    Backend::Mock(m) => m.zerotier_leave(&n.id),
                    Backend::Nm { zerotier_home, .. } => {
                        zerotier::leave(zerotier_home, &n.id).await
                    }
                };
                if let Err(e) = left {
                    tracing::error!(id = %n.id, "could not leave ZeroTier network: {e:#}");
                }
            }
        }
    }

    async fn netbird_up(
        &self,
        setup_key: Option<&str>,
        management_url: Option<&str>,
    ) -> Result<Response> {
        match &self.backend {
            Backend::Mock(m) => {
                let (browser, url, code) = m.netbird_login(setup_key);
                Ok(Response::NetbirdLogin {
                    status: if browser { "NeedsLogin" } else { "Connected" }.into(),
                    auth_url: url,
                    user_code: code,
                })
            }
            Backend::Nm { netbird_socket, .. } => {
                let outcome = netbird::login(netbird_socket, setup_key, management_url).await?;
                if outcome.needs_browser {
                    let Some(code) = outcome.user_code.clone() else {
                        return Err(anyhow!("NetBird asked for a sign-in but sent no code"));
                    };
                    // Finish in the background once the user has signed in.
                    let socket = netbird_socket.clone();
                    tokio::spawn(async move {
                        match netbird::finish_browser_login(&socket, &code).await {
                            Ok(()) => tracing::info!("NetBird sign-in finished, connecting"),
                            Err(e) => tracing::warn!("NetBird sign-in did not finish: {e:#}"),
                        }
                    });
                    return Ok(Response::NetbirdLogin {
                        status: "NeedsLogin".into(),
                        auth_url: outcome.auth_url,
                        user_code: outcome.user_code,
                    });
                }
                netbird::up(netbird_socket).await?;
                Ok(Response::NetbirdLogin {
                    status: netbird::status(netbird_socket)
                        .await
                        .unwrap_or_else(|_| "Connecting".into()),
                    auth_url: None,
                    user_code: None,
                })
            }
        }
    }

    /// Connects or disconnects NetBird as a pending change.
    async fn netbird_change(&self, up: bool) -> Result<PendingChange> {
        let mut changes = self.changes.lock().await;
        changes.check_free().map_err(user_error)?;
        let (snap, applied) = match &self.backend {
            Backend::Mock(m) => (Snapshot::Mock(Box::new(m.snapshot())), m.netbird_set_up(up)),
            Backend::Nm { netbird_socket, .. } => {
                let was_up = netbird::is_up(&netbird::status(netbird_socket).await?);
                let applied = if up {
                    netbird::up(netbird_socket).await
                } else {
                    netbird::down(netbird_socket).await
                };
                (Snapshot::Netbird(was_up), applied)
            }
        };
        let verb = if up { "connect" } else { "disconnect" };
        self.finish(&mut changes, format!("NetBird: {verb}"), snap, applied)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sidecar_proto::{UplinkKind, UsbMode};

    const KEY_A: &str = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";
    const KEY_B: &str = "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=";

    fn ctl(window_secs: u64) -> Arc<NetCtl> {
        NetCtl::new(
            Backend::Mock(MockNet::default()),
            Duration::from_secs(window_secs),
            None,
        )
    }

    fn mock(c: &NetCtl) -> &MockNet {
        match &c.backend {
            Backend::Mock(m) => m,
            _ => unreachable!(),
        }
    }

    fn pending(r: Response) -> PendingChange {
        match r {
            Response::ChangePending(p) => p,
            other => panic!("expected a pending change, got {other:?}"),
        }
    }

    fn join(ssid: &str, pw: Option<&str>) -> Request {
        Request::WifiConnect {
            ssid: ssid.into(),
            passphrase: pw.map(Into::into),
        }
    }

    fn wifi_name(c: &NetCtl) -> Option<String> {
        mock(c).with(|s| {
            s.links
                .iter()
                .find(|l| l.interface == "wlan0")
                .and_then(|l| l.name.clone())
        })
    }

    #[tokio::test]
    async fn join_then_confirm_keeps_it() {
        let c = ctl(60);
        let p = pending(c.perform(&join("Cafe", Some("password1"))).await.unwrap());
        assert_eq!(wifi_name(&c).as_deref(), Some("Cafe"));
        let token = p.token.clone().unwrap();
        assert_eq!(token.len(), 32);

        // Status shows it, without the token.
        let s = c.status().await.unwrap();
        let shown = s.pending_change.unwrap();
        assert_eq!(shown.id, p.id);
        assert_eq!(shown.token, None);

        // A second change is refused while one is pending.
        let r = c.perform(&join("Other", Some("password1"))).await.unwrap();
        assert!(matches!(r, Response::Error { ref message } if message.contains("waiting")));

        let r = c
            .perform(&Request::ConfirmChange {
                id: p.id,
                token: "wrong".into(),
            })
            .await
            .unwrap();
        assert!(matches!(r, Response::Error { .. }));
        let r = c
            .perform(&Request::ConfirmChange { id: p.id, token })
            .await
            .unwrap();
        assert_eq!(r, Response::ChangeConfirmed { id: p.id });
        c.tick(Instant::now() + Duration::from_secs(120))
            .await
            .unwrap();
        assert_eq!(wifi_name(&c).as_deref(), Some("Cafe"));
    }

    #[tokio::test]
    async fn unconfirmed_change_rolls_back() {
        let c = ctl(60);
        pending(
            c.perform(&join("Dead Spot", Some("password1")))
                .await
                .unwrap(),
        );
        assert_eq!(wifi_name(&c).as_deref(), Some("Dead Spot"));
        c.tick(Instant::now() + Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(wifi_name(&c).as_deref(), Some("Dead Spot"));
        c.tick(Instant::now() + Duration::from_secs(61))
            .await
            .unwrap();
        assert_eq!(wifi_name(&c).as_deref(), Some("Home"));
        assert!(c.status().await.unwrap().pending_change.is_none());
    }

    #[tokio::test]
    async fn failed_apply_rolls_back_immediately() {
        let c = ctl(60);
        let r = c
            .perform(&join("Cafe", Some("wrongpassword")))
            .await
            .unwrap();
        assert!(matches!(r, Response::Error { .. }));
        assert_eq!(wifi_name(&c).as_deref(), Some("Home"));
        assert!(c.changes.lock().await.check_free().is_ok());
    }

    #[tokio::test]
    async fn explicit_rollback() {
        let c = ctl(60);
        let p = pending(c.perform(&join("Cafe", None)).await.unwrap());
        let r = c
            .perform(&Request::RollbackChange { id: p.id })
            .await
            .unwrap();
        assert_eq!(r, Response::ChangeRolledBack { id: p.id });
        assert_eq!(wifi_name(&c).as_deref(), Some("Home"));
    }

    #[tokio::test]
    async fn status_reports_uplinks_and_usb() {
        let c = ctl(60);
        c.tick(Instant::now()).await.unwrap();
        let s = c.status().await.unwrap();
        let active: Vec<_> = s.uplinks.iter().filter(|u| u.active).collect();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].kind, UplinkKind::KnownWifi);
        let usb = s.usb.unwrap();
        assert_eq!(usb.dashboard_address.as_deref(), Some("10.12.194.1"));
        assert!(matches!(usb.mode, UsbMode::Shared { .. }));
        assert!(s.vpn.iter().any(|v| v.name == "tailscale"));
        // Metrics were "applied".
        assert!(mock(&c).with(|s| s.metrics.iter().any(|(i, m)| i == "wlan0" && *m == 100)));
    }

    #[tokio::test]
    async fn captive_portal_sign_in_session() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("portal/session.json");
        let c = NetCtl::new(
            Backend::Mock(MockNet::default()),
            Duration::from_secs(60),
            Some(file.clone()),
        );
        let t0 = Instant::now();
        c.tick(t0).await.unwrap();
        let r = c
            .perform(&Request::PortalSignIn { open: true })
            .await
            .unwrap();
        assert!(
            matches!(r, Response::Error { ref message } if message.contains("no network")),
            "{r:?}"
        );

        // Join a portal network (the mock's "Captive Cafe") and confirm it.
        let p = pending(c.perform(&join("Captive Cafe", None)).await.unwrap());
        c.perform(&Request::ConfirmChange {
            id: p.id,
            token: p.token.unwrap(),
        })
        .await
        .unwrap();
        c.tick(t0).await.unwrap();
        let s = c.status().await.unwrap();
        let portal = s.portal.expect("portal reported");
        assert_eq!(
            (portal.interface.as_str(), portal.network.as_deref()),
            ("wlan0", Some("Captive Cafe"))
        );
        assert!(portal.sign_in.is_none());

        let Response::PortalSignIn(si) = c
            .perform(&Request::PortalSignIn { open: true })
            .await
            .unwrap()
        else {
            panic!("expected a sign-in session")
        };
        assert_eq!(si.url, "http://10.12.194.1:8098/");
        let session: PortalSession =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(session.interface, "wlan0");
        assert!(
            !session.destination_allowed("10.12.194.5".parse().unwrap()),
            "USB link refused"
        );
        assert!(session.destination_allowed("192.168.1.1".parse().unwrap()));
        assert!(!session.dns.is_empty());
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644, "readable by the proxy's own user");
        }
        assert!(firewall(&c)
            .contains("sidecar-portal.service\" oifname { \"wlan0\", \"usb0\" } accept"));
        let s = c.status().await.unwrap();
        assert!(s.portal.unwrap().sign_in.unwrap().expires_in_secs > 500);

        // The mock "signs in" after 15 s: the network works, and the session ends by itself.
        c.tick(t0 + Duration::from_secs(16)).await.unwrap();
        c.tick(t0 + Duration::from_secs(19)).await.unwrap();
        let s = c.status().await.unwrap();
        assert!(s.portal.is_none());
        assert!(!file.exists());
        assert!(!firewall(&c).contains("sidecar-portal"));
    }

    #[tokio::test]
    async fn captive_portal_session_can_be_stopped_and_expires() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("session.json");
        let c = NetCtl::new(
            Backend::Mock(MockNet::default()),
            Duration::from_secs(60),
            Some(file.clone()),
        );
        mock(&c).with(|s| {
            let w = s.links.iter_mut().find(|l| l.interface == "wlan0").unwrap();
            w.connectivity = sidecar_proto::Connectivity::Portal;
        });
        let t0 = Instant::now();
        c.tick(t0).await.unwrap();
        c.perform(&Request::PortalSignIn { open: true })
            .await
            .unwrap();
        assert!(file.exists());
        assert_eq!(
            c.perform(&Request::PortalSignIn { open: false })
                .await
                .unwrap(),
            Response::Done
        );
        assert!(!file.exists());

        // Left open past its time: closed. (Mock sign-in is avoided by keeping the clock
        // before 15 s for the open, then jumping past the TTL.)
        c.perform(&Request::PortalSignIn { open: true })
            .await
            .unwrap();
        mock(&c).with(|s| {
            s.links
                .iter_mut()
                .for_each(|l| l.connectivity = sidecar_proto::Connectivity::Portal)
        });
        let st_opened = c.portal.lock().unwrap().as_ref().unwrap().opened;
        c.tick(st_opened + portal::SESSION_TTL + Duration::from_secs(1))
            .await
            .unwrap();
        assert!(!file.exists());
        assert!(c.portal.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn client_mode_gets_alias() {
        let c = ctl(60);
        mock(&c).with(|s| {
            s.usb.addresses = vec![("192.168.137.83".parse().unwrap(), 24)];
            s.usb.gateway = Some("192.168.137.1".parse().unwrap());
            s.usb.shared_method = Some(false);
        });
        c.tick(Instant::now()).await.unwrap();
        assert!(mock(&c).with(|s| s
            .usb
            .addresses
            .contains(&("192.168.137.250".parse().unwrap(), 24))));
        let s = c.status().await.unwrap();
        assert_eq!(
            s.usb.unwrap().dashboard_address.as_deref(),
            Some("192.168.137.250")
        );
    }

    #[tokio::test]
    async fn wireguard_lifecycle() {
        let c = ctl(60);
        let conf = format!(
            "[Interface]\nPrivateKey = {KEY_A}\nAddress = 10.8.0.2/32\n\n[Peer]\nPublicKey = {KEY_B}\n\
             AllowedIPs = 10.8.0.0/24, 192.168.1.0/24\nEndpoint = home.example.net:51820\n"
        );
        let r = c
            .perform(&Request::WireguardImport {
                name: "home".into(),
                config: conf.clone(),
            })
            .await
            .unwrap();
        assert_eq!(r, Response::Done);

        // A config that would hijack the USB link is refused.
        let bad = conf.replace("192.168.1.0/24", "10.0.0.0/8");
        let r = c
            .perform(&Request::WireguardImport {
                name: "bad".into(),
                config: bad,
            })
            .await
            .unwrap();
        assert!(matches!(r, Response::Error { ref message } if message.contains("USB link")));

        let p = pending(
            c.perform(&Request::VpnActivate {
                name: "home".into(),
            })
            .await
            .unwrap(),
        );
        c.tick(Instant::now()).await.unwrap();
        assert!(c
            .status()
            .await
            .unwrap()
            .vpn
            .iter()
            .any(|v| v.name == "home" && v.active));
        // Can't delete while running.
        let r = c
            .perform(&Request::VpnDelete {
                name: "home".into(),
            })
            .await
            .unwrap();
        assert!(matches!(r, Response::Error { .. }));
        // Not confirmed: it goes back down.
        c.tick(Instant::now() + Duration::from_secs(61))
            .await
            .unwrap();
        assert!(!c
            .status()
            .await
            .unwrap()
            .vpn
            .iter()
            .any(|v| v.name == "home" && v.active));
        let _ = p;
        let r = c
            .perform(&Request::VpnDelete {
                name: "home".into(),
            })
            .await
            .unwrap();
        assert_eq!(r, Response::Done);
    }

    #[tokio::test]
    async fn tailscale_exit_node_rolls_back() {
        let c = ctl(60);
        let p = pending(
            c.perform(&Request::TailscaleSetPrefs {
                accept_routes: Some(true),
                exit_node: ExitNodeChoice::Use {
                    ip: "100.64.0.2".into(),
                },
            })
            .await
            .unwrap(),
        );
        assert!(p.description.contains("100.64.0.2"));
        mock(&c).with(|s| {
            assert_eq!(s.tailscale.exit_node_ip, "100.64.0.2");
            assert!(s.tailscale.exit_node_allow_lan_access);
        });
        c.tick(Instant::now() + Duration::from_secs(61))
            .await
            .unwrap();
        mock(&c).with(|s| {
            assert_eq!(s.tailscale.exit_node_ip, "");
            assert!(!s.tailscale.route_all);
        });
    }

    #[tokio::test]
    async fn mock_wifi_list_and_tailscale_follow_state() {
        let c = ctl(60);
        pending(c.perform(&join("Cafe Guest", None)).await.unwrap());
        let Some(Response::WifiList { networks }) =
            c.perform(&Request::WifiList { rescan: false }).await
        else {
            panic!("expected a Wi-Fi list")
        };
        let in_use: Vec<_> = networks
            .iter()
            .filter(|n| n.in_use)
            .map(|n| n.ssid.as_str())
            .collect();
        assert_eq!(in_use, vec!["Cafe Guest"]);

        mock(&c).tailscale_patch(&tsctl::want_running_patch(false));
        let Some(Response::TailscaleStatus(t)) = c.perform(&Request::TailscaleStatus).await else {
            panic!("expected Tailscale status")
        };
        assert_eq!(t.backend_state, "Stopped");
    }

    #[tokio::test]
    async fn openvpn_import_and_rollback() {
        let c = ctl(60);
        let conf =
            "client\ndev tun\nremote vpn.example.net 1194\nauth-user-pass\n<ca>\nCERT\n</ca>\n";
        let r = c
            .perform(&Request::OpenvpnImport {
                name: "work".into(),
                config: conf.into(),
                username: None,
                password: None,
            })
            .await
            .unwrap();
        assert!(matches!(r, Response::Error { ref message } if message.contains("username")));
        let r = c
            .perform(&Request::OpenvpnImport {
                name: "work".into(),
                config: conf.into(),
                username: Some("me".into()),
                password: Some("pw".into()),
            })
            .await
            .unwrap();
        assert_eq!(r, Response::Done);
        let bad = c
            .perform(&Request::OpenvpnImport {
                name: "evil".into(),
                config: format!("{conf}up /tmp/x.sh\n"),
                username: Some("me".into()),
                password: Some("pw".into()),
            })
            .await
            .unwrap();
        assert!(matches!(bad, Response::Error { ref message } if message.contains("not allowed")));

        pending(
            c.perform(&Request::VpnActivate {
                name: "work".into(),
            })
            .await
            .unwrap(),
        );
        c.tick(Instant::now()).await.unwrap();
        let active = |c: &NetCtl| {
            mock(c)
                .vpn_profiles()
                .iter()
                .any(|v| v.name == "work" && v.kind == VpnKind::Openvpn && v.active)
        };
        assert!(active(&c));
        c.tick(Instant::now() + Duration::from_secs(61))
            .await
            .unwrap();
        assert!(!active(&c));
    }

    #[tokio::test]
    async fn status_shows_new_profile_at_once() {
        let c = ctl(60);
        c.tick(Instant::now()).await.unwrap();
        let conf = "client\nremote vpn.example.net\n<ca>\nCA\n</ca>\n<cert>\nC\n</cert>\n<key>\nK\n</key>\n";
        let r = c
            .perform(&Request::OpenvpnImport {
                name: "work".into(),
                config: conf.into(),
                username: None,
                password: None,
            })
            .await
            .unwrap();
        assert_eq!(r, Response::Done);
        let s = c.status().await.unwrap();
        assert!(s
            .vpn
            .iter()
            .any(|v| v.name == "work" && v.kind == VpnKind::Openvpn));
    }

    fn zt_join(id: &str, allow_default: bool) -> Request {
        Request::ZerotierJoin {
            network_id: id.into(),
            allow_default,
        }
    }

    fn zt_profile(c: &NetCtl, id: &str) -> Option<VpnProfileInfo> {
        mock(c).vpn_profiles().into_iter().find(|p| p.name == id)
    }

    #[tokio::test]
    async fn zerotier_join_confirm_and_leave() {
        let c = ctl(60);
        let id = "8056c2e21c000001";
        let p = pending(c.perform(&zt_join(id, false)).await.unwrap());
        assert!(p.description.contains(id), "{}", p.description);
        let r = c
            .perform(&Request::ConfirmChange {
                id: p.id,
                token: p.token.unwrap(),
            })
            .await
            .unwrap();
        assert!(matches!(r, Response::ChangeConfirmed { .. }));
        let prof = zt_profile(&c, id).expect("listed");
        assert_eq!(prof.kind, VpnKind::Zerotier);
        assert!(prof.active && !prof.full_tunnel);

        // Leaving can be undone too.
        let p = pending(
            c.perform(&Request::ZerotierLeave {
                network_id: id.into(),
            })
            .await
            .unwrap(),
        );
        assert!(zt_profile(&c, id).is_none());
        c.perform(&Request::RollbackChange { id: p.id })
            .await
            .unwrap();
        assert!(zt_profile(&c, id).is_some(), "rejoined after rollback");

        // Deleting is refused; leaving through the generic VPN switch works.
        c.tick(Instant::now()).await.unwrap();
        let r = c
            .perform(&Request::VpnDelete { name: id.into() })
            .await
            .unwrap();
        assert!(matches!(r, Response::Error { .. }));
        let p = pending(
            c.perform(&Request::VpnDeactivate { name: id.into() })
                .await
                .unwrap(),
        );
        assert!(p.description.starts_with("Leave ZeroTier"));
    }

    #[tokio::test]
    async fn zerotier_waiting_for_approval_names_device() {
        let c = ctl(60);
        let id = "0000c2e21c000001";
        let p = pending(c.perform(&zt_join(id, true)).await.unwrap());
        assert!(
            p.description.contains(MockNet::ZT_ADDRESS),
            "{}",
            p.description
        );
        assert!(p.description.contains("all traffic"));
        let prof = zt_profile(&c, id).unwrap();
        assert!(!prof.active);
        assert!(prof.detail.unwrap().contains("waiting for approval"));
        // Not confirmed: the join is undone.
        c.tick(Instant::now() + Duration::from_secs(61))
            .await
            .unwrap();
        assert!(zt_profile(&c, id).is_none());
    }

    #[tokio::test]
    async fn zerotier_route_over_usb_is_refused() {
        let c = ctl(60);
        // Put the USB link in client mode inside 10.0.0.0/8 so the mock route collides.
        mock(&c).with(|s| {
            s.usb.addresses = vec![("10.42.0.17".parse().unwrap(), 24)];
            s.usb.gateway = Some("10.42.0.1".parse().unwrap());
            s.usb.shared_method = Some(false);
        });
        c.tick(Instant::now()).await.unwrap();
        let r = c
            .perform(&zt_join("bad0c2e21c000001", false))
            .await
            .unwrap();
        let Response::Error { message } = r else {
            panic!("expected refusal, got {r:?}")
        };
        assert!(message.contains("USB link"), "{message}");
        assert!(zt_profile(&c, "bad0c2e21c000001").is_none());
        // No change is left pending.
        let p = pending(
            c.perform(&zt_join("8056c2e21c000001", false))
                .await
                .unwrap(),
        );
        assert!(p.id > 0);
    }

    #[tokio::test]
    async fn zerotier_guard_leaves_network_that_turns_bad() {
        let c = ctl(60);
        mock(&c).with(|s| {
            s.usb.addresses = vec![("10.42.0.17".parse().unwrap(), 24)];
            s.usb.gateway = Some("10.42.0.1".parse().unwrap());
            s.usb.shared_method = Some(false);
        });
        c.tick(Instant::now()).await.unwrap();
        let id = "0000c2e21c000002";
        let p = pending(c.perform(&zt_join(id, false)).await.unwrap());
        c.perform(&Request::ConfirmChange {
            id: p.id,
            token: p.token.unwrap(),
        })
        .await
        .unwrap();
        // The admin approves it later and the controller pushes 10.0.0.0/8.
        mock(&c).with(|s| {
            let n = s.zerotier.iter_mut().find(|n| n.id == id).unwrap();
            n.status = "OK".into();
            n.routes = vec!["10.0.0.0/8".parse().unwrap()];
        });
        c.tick(Instant::now()).await.unwrap();
        assert!(zt_profile(&c, id).is_none());
    }

    #[tokio::test]
    async fn headscale_switch_and_auth_key() {
        let c = ctl(60);
        let r = c
            .perform(&Request::TailscaleUp {
                login_server: Some("https://hs.example.net".into()),
                auth_key: None,
            })
            .await
            .unwrap();
        let Response::TailscaleLogin {
            backend_state,
            auth_url,
        } = r
        else {
            panic!("expected login, got {r:?}")
        };
        assert_eq!(backend_state, "NeedsLogin");
        assert!(auth_url.unwrap().starts_with("https://hs.example.net/"));
        let ts = c
            .status()
            .await
            .unwrap()
            .vpn
            .into_iter()
            .find(|p| p.name == "tailscale")
            .unwrap();
        assert!(ts
            .detail
            .unwrap()
            .contains("Headscale server https://hs.example.net"));

        let r = c
            .perform(&Request::TailscaleUp {
                login_server: Some("https://hs.example.net".into()),
                auth_key: Some("hskey-auth-123".into()),
            })
            .await
            .unwrap();
        assert!(matches!(r, Response::TailscaleLogin { auth_url: None, .. }));

        // Back to Tailscale's own servers: signed out again.
        let r = c
            .perform(&Request::TailscaleUp {
                login_server: Some(vpn::TAILSCALE_CONTROL_URL.into()),
                auth_key: None,
            })
            .await
            .unwrap();
        let Response::TailscaleLogin { auth_url, .. } = r else {
            panic!()
        };
        assert!(auth_url
            .unwrap()
            .starts_with("https://login.tailscale.com/"));
    }

    fn firewall(c: &NetCtl) -> String {
        c.persistent.lock().unwrap().firewall.clone()
    }

    #[tokio::test]
    async fn kill_switch_holds_until_user_turns_vpn_off() {
        let c = ctl(60);
        c.startup().await;
        assert!(firewall(&c).contains("tcp dport { 80, 443 } drop"));
        assert!(!firewall(&c).contains("chain output"));

        mock(&c)
            .profile_add("home", VpnKind::Wireguard, true)
            .unwrap();
        let p = pending(
            c.perform(&Request::VpnActivate {
                name: "home".into(),
            })
            .await
            .unwrap(),
        );
        c.perform(&Request::ConfirmChange {
            id: p.id,
            token: p.token.unwrap(),
        })
        .await
        .unwrap();
        assert!(firewall(&c).contains("chain output"), "armed at once");
        let ks = c.status().await.unwrap().kill_switch.unwrap();
        assert_eq!(ks.armed_for, vec!["home".to_string()]);
        assert!(!ks.blocking);

        // The tunnel drops by itself: still holding, now blocking.
        mock(&c).with(|s| s.profiles.iter_mut().for_each(|p| p.2 = false));
        c.tick(Instant::now()).await.unwrap();
        assert!(firewall(&c).contains("counter reject"));
        assert!(c.status().await.unwrap().kill_switch.unwrap().blocking);

        // The user turns it off: released.
        c.perform(&Request::VpnDeactivate {
            name: "home".into(),
        })
        .await
        .unwrap();
        assert!(!firewall(&c).contains("chain output"));
        assert!(c.status().await.unwrap().kill_switch.is_none());
    }

    #[tokio::test]
    async fn kill_switch_can_be_turned_off_and_split_tunnels_never_arm() {
        let c = ctl(60);
        c.startup().await;
        mock(&c)
            .profile_add("split", VpnKind::Wireguard, false)
            .unwrap();
        c.perform(&Request::VpnActivate {
            name: "split".into(),
        })
        .await
        .unwrap();
        c.perform(&Request::RollbackChange { id: 1 }).await.unwrap();
        mock(&c).profile_set_active("split", true).unwrap();
        c.tick(Instant::now()).await.unwrap();
        assert!(!firewall(&c).contains("chain output"));

        mock(&c)
            .profile_add("full", VpnKind::Openvpn, true)
            .unwrap();
        mock(&c).profile_set_active("full", true).unwrap();
        c.tick(Instant::now()).await.unwrap();
        assert!(firewall(&c).contains("chain output"));
        let p = pending(
            c.perform(&Request::NetSettingsSet {
                dashboard_on_networks: None,
                kill_switch: Some(false),
            })
            .await
            .unwrap(),
        );
        assert_eq!(p.description, "VPN kill switch off");
        assert!(!firewall(&c).contains("chain output"));
        assert!(c.status().await.unwrap().kill_switch.is_none());
    }

    #[tokio::test]
    async fn dashboard_on_wifi_is_opt_in_and_rolls_back() {
        let c = ctl(60);
        c.startup().await;
        let s = c.status().await.unwrap().settings.unwrap();
        assert!(!s.dashboard_on_networks && s.kill_switch);
        let p = pending(
            c.perform(&Request::NetSettingsSet {
                dashboard_on_networks: Some(true),
                kill_switch: None,
            })
            .await
            .unwrap(),
        );
        assert!(p.description.contains("Wi-Fi"));
        assert!(!firewall(&c).contains("tcp dport { 80, 443 } drop"));
        // Not confirmed: closed again.
        c.tick(Instant::now() + Duration::from_secs(61))
            .await
            .unwrap();
        assert!(firewall(&c).contains("tcp dport { 80, 443 } drop"));
        assert!(
            !c.status()
                .await
                .unwrap()
                .settings
                .unwrap()
                .dashboard_on_networks
        );
        let r = c
            .perform(&Request::NetSettingsSet {
                dashboard_on_networks: Some(false),
                kill_switch: None,
            })
            .await
            .unwrap();
        assert!(matches!(r, Response::Error { .. }), "nothing to change");
    }

    #[tokio::test]
    async fn netbird_login_and_disconnect() {
        let c = ctl(60);
        // Can't connect before logging in.
        let r = c
            .perform(&Request::VpnActivate {
                name: "netbird".into(),
            })
            .await
            .unwrap();
        assert!(matches!(r, Response::Error { .. }));

        let r = c
            .perform(&Request::NetbirdUp {
                setup_key: None,
                management_url: None,
            })
            .await
            .unwrap();
        let Response::NetbirdLogin {
            auth_url,
            user_code,
            ..
        } = r
        else {
            panic!("expected a login answer")
        };
        assert!(auth_url.is_some() && user_code.is_some());
        assert!(mock(&c).with(|s| s.netbird_up));

        let p = pending(
            c.perform(&Request::VpnDeactivate {
                name: "netbird".into(),
            })
            .await
            .unwrap(),
        );
        assert!(p.description.contains("NetBird"));
        assert!(!mock(&c).with(|s| s.netbird_up));
        c.tick(Instant::now() + Duration::from_secs(61))
            .await
            .unwrap();
        assert!(mock(&c).with(|s| s.netbird_up), "rolled back to connected");
        let r = c
            .perform(&Request::VpnDelete {
                name: "netbird".into(),
            })
            .await
            .unwrap();
        assert!(matches!(r, Response::Error { .. }));
    }

    #[test]
    fn blobs_are_root_only_files() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = std::env::temp_dir().join(format!("sidecar-blobs-{}", std::process::id()));
        let cfg = openvpn::parse_openvpn(
            "client\nremote a.example\n<ca>\nCA\n</ca>\n<cert>\nC\n</cert>\n<key>\nK\n</key>\n",
            &[],
        )
        .unwrap();
        let dir = openvpn_dir(&tmp, "work");
        let files = write_blobs(&dir, &cfg).unwrap();
        assert_eq!(files.len(), 3);
        for (_, path) in &files {
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{path}");
        }
        assert_eq!(std::fs::read_to_string(&files[0].1).unwrap(), "CA\n");
        // Re-import replaces the old files.
        assert!(write_blobs(&dir, &cfg).is_ok());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn tokens_are_random() {
        assert_ne!(random_token().unwrap(), random_token().unwrap());
    }
}
