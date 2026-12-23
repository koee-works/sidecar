//! `sidecar-web`: Sidecar's unprivileged web app.
//!
//! It listens on localhost only. Caddy sits in front of it, and Authelia (through Caddy's
//! `forward_auth`) decides who gets in and passes the signed-in user in `Remote-User`.
//! Anything that needs system privileges goes to `sidecar-helper` over its Unix socket.
//! App data (notes, ...) is encrypted in the vault, which the user unlocks separately.

mod addons;
mod addons_api;
mod api;
mod drives;
mod files;
mod files_api;
mod guac;
mod helper;
mod net_api;
mod notes;
mod power;
mod prefs;
mod remote;
mod remote_api;
mod rescue;
mod security;
mod setup;
mod ssh;
mod sync_api;
mod traffic;
mod update;
mod usage;
mod vault;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::prefs::PrefsStore;
use crate::vault::{KdfParams, Vault};

pub struct AppState {
    pub helper_socket: PathBuf,
    pub logout_url: Option<String>,
    pub require_remote_user: bool,
    /// Development only: allow first-boot setup from any address, not just the USB link.
    pub setup_any_address: bool,
    pub vault: Vault,
    /// The owner's files, encrypted in the vault.
    pub files: files::Files,
    /// USB drives plugged into the Pi.
    pub drives: drives::Drives,
    pub prefs: PrefsStore,
    /// Connection to the host computer: transfer area, clipboard shelf, links to open.
    pub hostlink: sidecar_hostlink::HostLink,
    /// Optional apps in containers, through the add-on manager.
    pub addons: addons::Addons,
    /// Remote (SSH, RDP, VNC): tickets waiting for their WebSocket, open session count.
    pub sessions: remote::Sessions,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sidecar_web=info".into()),
        )
        .init();

    let listen: SocketAddr = env_or("SIDECAR_LISTEN", "127.0.0.1:8080")
        .parse()
        .context("SIDECAR_LISTEN must be host:port")?;
    let idle_minutes: u64 = env_or("SIDECAR_VAULT_IDLE_MINUTES", "30")
        .parse()
        .context("SIDECAR_VAULT_IDLE_MINUTES must be a number")?;
    let data_dir = PathBuf::from(env_or("SIDECAR_DATA_DIR", "/var/lib/sidecar"));

    let hostlink = sidecar_hostlink::HostLink::from_env(&data_dir)?;
    hostlink
        .prepare()
        .await
        .with_context(|| format!("preparing {}", hostlink.store.dir().display()))?;

    let vault_dir = data_dir.join("vault");
    let vault = Vault::new(
        vault_dir.clone(),
        KdfParams::default(),
        Duration::from_secs(idle_minutes.max(1) * 60),
    );
    let files = files::Files::new(&vault_dir);
    if let Err(e) = files.prepare() {
        tracing::warn!("files: could not clear unfinished uploads: {e}");
    }

    let state = Arc::new(AppState {
        helper_socket: env_or("SIDECAR_HELPER_SOCKET", sidecar_proto::DEFAULT_SOCKET_PATH).into(),
        logout_url: std::env::var("SIDECAR_LOGOUT_URL")
            .ok()
            .filter(|s| !s.is_empty()),
        require_remote_user: env_or("SIDECAR_REQUIRE_REMOTE_USER", "1") != "0",
        setup_any_address: env_or("SIDECAR_SETUP_ANY_ADDRESS", "0") == "1",
        vault,
        files,
        drives: drives::Drives::new(env_or(
            "SIDECAR_USB_DRIVES_DIR",
            sidecar_proto::USB_DRIVES_DIR,
        )),
        prefs: PrefsStore::new(data_dir.join("prefs.json")),
        hostlink,
        addons: addons::Addons::from_env()?,
        sessions: remote::Sessions::default(),
    });
    if !state.require_remote_user {
        tracing::warn!("SIDECAR_REQUIRE_REMOTE_USER=0: requests without a signed-in user are allowed (development only)");
    }

    // Unplugging the host locks the vault and signs everyone out (lock on unplug).
    let mut host_events = state.hostlink.shelf.subscribe();
    let unplug_state = state.clone();
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match host_events.recv().await {
                Ok(sidecar_hostlink::HostEvent::Unplugged) => {
                    unplug_state.vault.lock();
                    tracing::info!("host unplugged: vault locked");
                    let req = sidecar_proto::Request::EndSignInSessions;
                    if let helper::CallResult::Ok(_) =
                        helper::call(&unplug_state.helper_socket, &req).await
                    {
                        tracing::info!("host unplugged: sign-in sessions ended");
                    } else {
                        tracing::warn!("host unplugged: could not end sign-in sessions");
                    }
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    });

    // Tickets carry passwords read from the vault; drop them when it locks. Open remote
    // sessions watch the same signal and end themselves.
    let mut locks = state.vault.lock_events();
    let ticket_state = state.clone();
    tokio::spawn(async move {
        while locks.changed().await.is_ok() {
            ticket_state.sessions.forget_tickets();
        }
    });

    // Add-ons follow the vault: their folders open and close with it.
    tokio::spawn(addons::follow_vault(state.clone()));

    // Lock the vault when it has been idle, even if nobody makes a request.
    let timer_state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        loop {
            tick.tick().await;
            timer_state.vault.expire_if_idle();
        }
    });

    // The rescue page on the rescue hotspot ("off" to leave it out, e.g. in development).
    let rescue_listen = env_or(
        "SIDECAR_RESCUE_LISTEN",
        &format!("{}:{}", rescue::RESCUE_ADDRESS, rescue::RESCUE_PORT),
    );
    if rescue_listen != "off" {
        let addr: SocketAddr = rescue_listen
            .parse()
            .context("SIDECAR_RESCUE_LISTEN must be host:port or off")?;
        let rescue_state = state.clone();
        tokio::spawn(async move {
            if let Err(e) = rescue::serve_hotspot(rescue_state, addr).await {
                tracing::warn!("rescue page not available: {e:#}");
            }
        });
    }

    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    tracing::info!(%listen, data = %data_dir.display(), "sidecar-web listening");
    axum::serve(listener, api::router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}
