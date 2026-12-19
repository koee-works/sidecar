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
use sidecar_net::openvpn::{self, OpenVpnConfig};
use sidecar_net::uplink::{Decision, LinkObservation, Policy, Supervisor};
use sidecar_net::vpn;
use sidecar_proto::{
    ExitNodeChoice, NetworkSummary, PendingChange, Request, Response, UsbLink, VpnKind,
    VpnProfileInfo,
};
use zbus::zvariant::OwnedObjectPath;

use crate::netmock::{MockNet, MockState};
use crate::{netbird, network, nm, tsctl};

/// How often the supervisor looks at the links.
pub const TICK: Duration = Duration::from_secs(3);

pub enum Backend {
    Nm {
        tailscale_socket: PathBuf,
        netbird_socket: PathBuf,
        /// Root-only directory for imported certificates and keys.
        state_dir: PathBuf,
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
    Mock(Box<MockState>),
}

#[derive(Default)]
struct Observed {
    decision: Option<Decision>,
    plan: Option<AddressPlan>,
    vpn: Vec<VpnProfileInfo>,
}

pub struct NetCtl {
    backend: Backend,
    /// Held for the whole of a change, so changes never interleave.
    changes: tokio::sync::Mutex<ChangeManager<Snapshot>>,
    supervisor: Mutex<Supervisor>,
    observed: Mutex<Observed>,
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
    pub fn new(backend: Backend, confirm_window: Duration) -> Arc<Self> {
        Arc::new(NetCtl {
            backend,
            changes: tokio::sync::Mutex::new(ChangeManager::new(confirm_window)),
            supervisor: Mutex::new(Supervisor::new(Policy::default(), Instant::now())),
            observed: Mutex::new(Observed::default()),
        })
    }

    /// Startup: an unconfirmed change from a previous run must not survive.
    pub async fn startup(&self) {
        if let Backend::Nm { .. } = self.backend {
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
        let (links, usb, vpn) = self.observe().await?;
        let decision = self.supervisor.lock().unwrap().evaluate(now, &links);
        for (iface, metric) in &decision.metric_changes {
            if let Err(e) = self.set_route_metric(iface, *metric).await {
                tracing::warn!("could not set route metric of {iface}: {e:#}");
                self.supervisor.lock().unwrap().reset_metrics();
            }
        }
        let plan = address::plan(&usb);
        if let Some((addr, prefix)) = plan.add_alias {
            tracing::info!(%addr, "adding stable dashboard address to {}", usb.interface);
            if let Err(e) = self.add_address(&usb.interface, addr, prefix).await {
                tracing::warn!("could not add {addr} to {}: {e:#}", usb.interface);
            }
        }
        let mut o = self.observed.lock().unwrap();
        o.decision = Some(decision);
        o.plan = Some(plan);
        o.vpn = vpn;
        Ok(())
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
                        },
                    );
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
            _ => Err(anyhow!("snapshot does not match the backend")),
        }
    }

    async fn commit(&self, snap: Snapshot) -> Result<()> {
        match snap {
            Snapshot::Nm(cp) => nm::checkpoint_destroy(&cp).await,
            Snapshot::Tailscale(_) | Snapshot::Netbird(_) | Snapshot::Mock(_) => Ok(()),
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
                | Request::TailscaleUp
                | Request::TailscaleDown
                | Request::TailscaleSetPrefs { .. }
                | Request::ConfirmChange { .. }
                | Request::RollbackChange { .. }
        );
        let response = self.perform_inner(req).await;
        if changes_vpn {
            self.refresh_vpn().await;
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
            Request::TailscaleUp => self.tailscale_up().await,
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
            Request::WifiList { .. } | Request::TailscaleStatus => match &self.backend {
                // Keep the mock's sample answers consistent with the simulated network.
                Backend::Mock(m) => Ok(m.adjust(crate::mock::perform(req.clone()))),
                Backend::Nm { .. } => return None,
            },
            // Not networking: main.rs handles these.
            Request::SetupStatus | Request::SetInitialUser { .. } => return None,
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

    async fn tailscale_up(&self) -> Result<Response> {
        match &self.backend {
            Backend::Mock(m) => {
                m.tailscale_patch(&tsctl::want_running_patch(true));
                let logged_in = m.with(|s| s.tailscale_logged_in);
                Ok(Response::TailscaleLogin {
                    backend_state: if logged_in { "Running" } else { "NeedsLogin" }.into(),
                    auth_url: (!logged_in).then(|| "https://login.tailscale.com/a/mock".into()),
                })
            }
            Backend::Nm {
                tailscale_socket, ..
            } => {
                let (backend_state, auth_url) = tsctl::up(tailscale_socket).await?;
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
