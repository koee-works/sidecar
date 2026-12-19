//! `sidecar-helper`: the only Sidecar process with system privileges.
//!
//! It listens on a Unix socket and performs a closed set of actions (see
//! `sidecar_proto::Request`). It never takes commands, paths or URLs from the client.
//! Access is limited by the socket's file mode (0660, group `sidecar`): run it from
//! systemd with `Group=sidecar` so the socket gets that group.

mod mock;
mod network;
mod setup;
mod tailscale;
mod wifi;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sidecar_proto::{Request, Response, DEFAULT_SOCKET_PATH, MAX_REQUEST_BYTES};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;

struct Config {
    socket: PathBuf,
    tailscale_socket: PathBuf,
    authelia_users: PathBuf,
    mock: bool,
    /// Mock mode only: whether setup has created a user.
    mock_user: std::sync::atomic::AtomicBool,
}

fn parse_args() -> Result<Config> {
    let mut cfg = Config {
        socket: DEFAULT_SOCKET_PATH.into(),
        tailscale_socket: tailscale::DEFAULT_SOCKET.into(),
        authelia_users: "/etc/authelia/users.yml".into(),
        mock: false,
        mock_user: Default::default(),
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
            "-h" | "--help" => {
                println!(
                    "usage: sidecar-helper [--socket PATH] [--tailscale-socket PATH] [--authelia-users PATH] [--mock]\n\n\
                     --mock  answer with sample data instead of touching the system (for development)"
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
    let cfg = Arc::new(parse_args()?);

    let listener = bind(&cfg.socket)?;
    tracing::info!(socket = %cfg.socket.display(), mock = cfg.mock, "sidecar-helper listening");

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
    let _ = std::fs::remove_file(&cfg.socket);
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

async fn handle(stream: UnixStream, cfg: &Config) -> Result<()> {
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

async fn perform(req: Request, cfg: &Config) -> Response {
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
            Request::EndSignInSessions => Response::SignInSessionsEnded,
            other => mock::perform(other),
        };
    }
    let result = match req {
        Request::WifiList { rescan } => wifi::list_networks(rescan)
            .await
            .map(|networks| Response::WifiList { networks }),
        Request::TailscaleStatus => tailscale::status(&cfg.tailscale_socket)
            .await
            .map(Response::TailscaleStatus),
        Request::NetworkStatus => network::status().await.map(Response::NetworkStatus),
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
        Request::WifiConnect { ssid, passphrase } => {
            network::wifi_connect(&ssid, passphrase.as_deref())
                .await
                .map(|()| Response::WifiConnected { ssid })
        }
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
