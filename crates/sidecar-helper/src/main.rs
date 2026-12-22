//! `sidecar-helper`: the only Sidecar process with system privileges.
//!
//! It listens on a Unix socket and performs a closed set of actions (see
//! `sidecar_proto::Request`). It never takes commands, paths or URLs from the client.
//! Access is limited by the socket's file mode (0660, group `sidecar`): run it from
//! systemd with `Group=sidecar` so the socket gets that group.

mod bluetooth;
mod clock;
mod mock;
mod netbird;
mod netctl;
mod netmock;
mod network;
mod nm;
mod power;
mod radio;
mod rescue;
mod setup;
mod tailscale;
mod tsctl;
mod update;
mod usb;
mod wifi;
mod zerotier;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sidecar_proto::{Request, Response, DEFAULT_SOCKET_PATH, MAX_REQUEST_BYTES};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;

/// Everything a request handler needs.
pub type App = (Config, Arc<netctl::NetCtl>, Arc<rescue::Rescue>);

pub struct Config {
    socket: PathBuf,
    tailscale_socket: PathBuf,
    authelia_users: PathBuf,
    mock: bool,
    /// Seconds a risky network change waits for the browser to confirm it.
    confirm_secs: u64,
    netbird_socket: PathBuf,
    state_dir: PathBuf,
    zerotier_home: PathBuf,
    /// Mock mode only: whether setup has created a user.
    mock_user: std::sync::atomic::AtomicBool,
    /// Mock mode only: the Wi-Fi country. None at first, like a freshly flashed Sidecar.
    mock_wifi_country: std::sync::Mutex<Option<String>>,
    /// Mock mode only: a pretend update.
    mock_update: update::Mock,
    /// Leave the Bluetooth rescue remote out entirely.
    no_bluetooth: bool,
    /// Mock mode only: whether the Sidecar is asleep.
    mock_sleeping: std::sync::atomic::AtomicBool,
    /// Captive portal sign-in session file (`None` in mock mode unless given).
    portal_session: Option<PathBuf>,
}

fn parse_args() -> Result<Config> {
    let mut cfg = Config {
        socket: DEFAULT_SOCKET_PATH.into(),
        tailscale_socket: tailscale::DEFAULT_SOCKET.into(),
        authelia_users: "/etc/authelia/users.yml".into(),
        mock: false,
        confirm_secs: sidecar_net::change::DEFAULT_CONFIRM_WINDOW.as_secs(),
        netbird_socket: netbird::DEFAULT_SOCKET.into(),
        state_dir: "/var/lib/sidecar-helper".into(),
        zerotier_home: zerotier::DEFAULT_HOME.into(),
        mock_user: Default::default(),
        mock_sleeping: Default::default(),
        mock_wifi_country: Default::default(),
        mock_update: Default::default(),
        no_bluetooth: false,
        portal_session: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--socket" => cfg.socket = args.next().context("--socket needs a path")?.into(),
            "--tailscale-socket" => {
                cfg.tailscale_socket = args
                    .next()
                    .context("--tailscale-socket needs a path")?
                    .into()
            }
            "--authelia-users" => {
                cfg.authelia_users = args.next().context("--authelia-users needs a path")?.into()
            }
            "--mock" => cfg.mock = true,
            "--no-bluetooth" => cfg.no_bluetooth = true,
            "--netbird-socket" => {
                cfg.netbird_socket = args.next().context("--netbird-socket needs a path")?.into()
            }
            "--zerotier-dir" => {
                cfg.zerotier_home = args.next().context("--zerotier-dir needs a path")?.into()
            }
            "--portal-session" => {
                cfg.portal_session =
                    Some(args.next().context("--portal-session needs a path")?.into())
            }
            "--state-dir" => {
                cfg.state_dir = args.next().context("--state-dir needs a path")?.into()
            }
            "--confirm-seconds" => {
                cfg.confirm_secs = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|s| (15..=600).contains(s))
                    .context("--confirm-seconds needs a number from 15 to 600")?
            }
            "-h" | "--help" => {
                println!(
                    "usage: sidecar-helper [--socket PATH] [--tailscale-socket PATH] [--netbird-socket PATH]\n\
                     [--authelia-users PATH] [--state-dir DIR] [--zerotier-dir DIR] [--confirm-seconds N] [--mock]\n\
                     [--no-bluetooth] [--portal-session PATH]\n\n\
                     --mock             simulate the system instead of touching it (for development)\n\
                     --confirm-seconds  how long a network change waits for confirmation (default 60)\n\
                     --no-bluetooth     don't offer the Bluetooth rescue remote\n\
                     --portal-session   where captive portal sign-in sessions go for sidecar-portal\n\
                     \x20                  (default /run/sidecar-portal/session.json; none with --mock)"
                );
                std::process::exit(0);
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    Ok(cfg)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sidecar_helper=info".into()),
        )
        .init();
    let cfg = parse_args()?;
    let backend = if cfg.mock {
        netctl::Backend::Mock(netmock::MockNet::default())
    } else {
        netctl::Backend::Nm {
            tailscale_socket: cfg.tailscale_socket.clone(),
            netbird_socket: cfg.netbird_socket.clone(),
            state_dir: cfg.state_dir.clone(),
            zerotier_home: cfg.zerotier_home.clone(),
        }
    };
    let portal_session = cfg
        .portal_session
        .clone()
        .or_else(|| (!cfg.mock).then(|| sidecar_net::portal::SESSION_FILE.into()));
    let net = netctl::NetCtl::new(
        backend,
        Duration::from_secs(cfg.confirm_secs),
        portal_session,
    );
    net.startup().await;
    tokio::spawn(net.clone().run());
    let rescue = rescue::Rescue::new(&cfg.state_dir, cfg.mock);
    let start_bluetooth = !cfg.mock && !cfg.no_bluetooth;
    let cfg: Arc<App> = Arc::new((cfg, net, rescue));
    tokio::spawn(rescue::Rescue::watch(cfg.clone()));
    if start_bluetooth {
        let app = cfg.clone();
        let runner: bluetooth::Runner = Arc::new(move |command, phone| {
            let app = app.clone();
            Box::pin(async move {
                app.2
                    .command(&app, command, sidecar_proto::RescueVia::Bluetooth, phone)
                    .await
            })
        });
        tokio::spawn(cfg.2.bluetooth.clone().run(runner));
    }

    let listener = bind(&cfg.0.socket)?;
    tracing::info!(socket = %cfg.0.socket.display(), mock = cfg.0.mock, "sidecar-helper listening");

    let slots = Arc::new(Semaphore::new(4));
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            accepted = listener.accept() => {
                let (stream, _) = match accepted {
                    Ok(s) => s,
                    Err(e) => { tracing::warn!("accept failed: {e}"); continue; }
                };
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    tracing::warn!("busy, dropping connection");
                    continue;
                };
                let cfg = cfg.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle(stream, &cfg).await {
                        tracing::warn!("connection error: {e:#}");
                    }
                    drop(permit);
                });
            }
        }
    }
    let _ = std::fs::remove_file(&cfg.0.socket);
    Ok(())
}

fn bind(path: &Path) -> Result<UnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("removing stale {}", path.display())),
    }
    let listener =
        UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    Ok(listener)
}

async fn handle(stream: UnixStream, cfg: &Arc<App>) -> Result<()> {
    let peer = stream.peer_cred().ok();
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read.take(MAX_REQUEST_BYTES as u64));
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .context("client sent nothing")??;

    let response = match serde_json::from_str::<Request>(line.trim()) {
        Ok(req) => {
            tracing::info!(uid = peer.map(|p| p.uid()), action = %req, "request");
            match req.validate() {
                Ok(()) => perform(req, cfg).await,
                Err(msg) => Response::error(msg),
            }
        }
        Err(e) => Response::error(format!("invalid request: {e}")),
    };

    let mut out = serde_json::to_vec(&response)?;
    out.push(b'\n');
    write.write_all(&out).await?;
    write.shutdown().await?;
    Ok(())
}

pub(crate) fn perform<'a>(
    req: Request,
    app: &'a Arc<App>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send + 'a>> {
    Box::pin(perform_inner(req, app))
}

async fn perform_inner(req: Request, app: &Arc<App>) -> Response {
    let (cfg, net, _) = &**app;
    // Networking actions (status, joining Wi-Fi, VPNs, confirm/rollback) go to the
    // controller, which handles --mock itself.
    if let Some(r) = net.perform(&req).await {
        return r;
    }
    // Phone rescue (commands, hotspot, Bluetooth pairing) handles --mock itself too.
    if let Some(r) = rescue::Rescue::perform(app, &req).await {
        return r;
    }
    if cfg.mock {
        use std::sync::atomic::Ordering;
        return match req {
            Request::SetupStatus => Response::SetupStatus {
                users_exist: cfg.mock_user.load(Ordering::SeqCst),
            },
            Request::SetInitialUser { username, .. } => {
                if cfg.mock_user.swap(true, Ordering::SeqCst) {
                    Response::error("setup is already done: a sign-in user exists")
                } else {
                    Response::InitialUserCreated { username }
                }
            }
            Request::WifiRadio | Request::WifiCountrySet { .. } => {
                let mut c = cfg.mock_wifi_country.lock().unwrap();
                if let Request::WifiCountrySet { country } = req {
                    *c = Some(country);
                }
                Response::WifiRadio(sidecar_proto::WifiRadio {
                    enabled: c.is_some(),
                    country: c.clone(),
                })
            }
            Request::UpdateStatus
            | Request::UpdateCheck
            | Request::UpdateInstall
            | Request::UpdateAutoCheck { .. } => cfg.mock_update.perform(&req),
            Request::EndSignInSessions => Response::SignInSessionsEnded,
            // A development machine's clock is its own business.
            Request::SetClockFromHost { .. } => Response::ClockFromHost { changed: false },
            Request::PowerStatus => Response::PowerStatus {
                sleeping: cfg.mock_sleeping.load(Ordering::SeqCst),
            },
            Request::Sleep | Request::Wake => {
                cfg.mock_sleeping
                    .store(req == Request::Sleep, Ordering::SeqCst);
                Response::Done
            }
            // Pretend: a development machine shouldn't switch off.
            Request::PowerOff | Request::Reboot => {
                tracing::info!(action = %req, "mock: would power down now");
                cfg.mock_sleeping.store(false, Ordering::SeqCst);
                Response::Done
            }
            other => mock::perform(other),
        };
    }
    let result = match req {
        Request::WifiList { rescan } => wifi::list_networks(rescan)
            .await
            .map(|networks| Response::WifiList { networks }),
        Request::WifiRadio => radio::status(&cfg.state_dir).await.map(Response::WifiRadio),
        Request::WifiCountrySet { country } => radio::set_country(&cfg.state_dir, &country)
            .await
            .map(Response::WifiRadio),
        Request::TailscaleStatus => tailscale::status(&cfg.tailscale_socket)
            .await
            .map(Response::TailscaleStatus),
        Request::SetupStatus => Ok(Response::SetupStatus {
            users_exist: setup::users_exist(&cfg.authelia_users),
        }),
        Request::SetInitialUser {
            username,
            password_hash,
        } => setup::create_initial_user(
            &cfg.authelia_users,
            "authelia.service",
            &username,
            &password_hash,
        )
        .await
        .map(|()| Response::InitialUserCreated { username }),
        Request::EndSignInSessions => setup::end_sign_in_sessions("authelia.service")
            .await
            .map(|()| Response::SignInSessionsEnded),
        Request::SetClockFromHost { unix_ms } => clock::set_from_host(unix_ms)
            .await
            .map(|changed| Response::ClockFromHost { changed }),
        Request::PowerStatus => power::sleeping()
            .await
            .map(|sleeping| Response::PowerStatus { sleeping }),
        Request::Sleep => power::set_sleeping(true).await.map(|()| Response::Done),
        Request::Wake => power::set_sleeping(false).await.map(|()| Response::Done),
        Request::UpdateStatus => Ok(Response::UpdateStatus(update::status())),
        Request::UpdateCheck => update::check().await,
        Request::UpdateInstall => update::install().await,
        Request::UpdateAutoCheck { on } => update::set_auto_check(on),
        Request::PowerOff => power::schedule(power::Off::PowerOff)
            .await
            .map(|()| Response::Done),
        Request::Reboot => power::schedule(power::Off::Reboot)
            .await
            .map(|()| Response::Done),
        Request::UsbDrives => usb::list().map(|drives| Response::UsbDrives { drives }),
        Request::UsbDriveEject { id } => usb::eject(&id).await.map(|()| Response::Done),
        Request::UsbDriveOpen { id } => usb::open(&id).await.map(|()| Response::Done),
        other => Err(anyhow::anyhow!("unhandled action {other}")),
    };
    result.unwrap_or_else(|e| {
        tracing::warn!("action failed: {e:#}");
        Response::error(format!("{e:#}"))
    })
}

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("installing SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {},
        _ = term.recv() => {},
    }
}
