//! `sidecar-addons`: installs, starts and stops add-ons.
//!
//! Runs as root, because it creates Linux accounts, opens encrypted folders and loads firewall
//! rules. Like `sidecar-helper` it listens on a Unix socket only group `sidecar` can use, and
//! performs a closed list of actions (`proto::Request`). Containers themselves run without
//! root: each under its own account, through rootless Podman.

mod fscrypt;
mod manager;
mod mock;
mod syncer;
mod system;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sidecar_addons::proto::{Request, Response, DEFAULT_SOCKET_PATH, MAX_REQUEST_BYTES};
use sidecar_addons::sync::SyncRequest;
use sidecar_addons::STATE_DIR;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

enum Backend {
    Real(Arc<manager::Manager>),
    Mock(Box<mock::Mock>),
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sidecar_addons=info".into()),
        )
        .init();

    let mut socket = PathBuf::from(DEFAULT_SOCKET_PATH);
    let mut mock = false;
    let mut domain = std::env::var("SIDECAR_DOMAIN").unwrap_or_default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--socket" => socket = args.next().context("--socket needs a path")?.into(),
            "--domain" => domain = args.next().context("--domain needs a name")?,
            "--mock" => mock = true,
            "-h" | "--help" => {
                println!(
                    "usage: sidecar-addons [--socket PATH] [--domain NAME] [--mock]\n\n\
                     --domain  hostname suffix (default: $SIDECAR_DOMAIN)\n\
                     --mock    pretend to install and run add-ons (for development)"
                );
                return Ok(());
            }
            other => bail!("unknown argument: {other}"),
        }
    }

    let backend = Arc::new(if mock {
        Backend::Mock(Box::default())
    } else {
        if domain.is_empty()
            || !domain
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.".contains(&b))
        {
            bail!("SIDECAR_DOMAIN must be a plain hostname");
        }
        let m = manager::Manager::load(Path::new(STATE_DIR), &domain)?;
        m.startup().await;
        Backend::Real(m)
    });

    let listener = bind(&socket)?;
    tracing::info!(socket = %socket.display(), mock, "sidecar-addons listening");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = term.recv() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let backend = backend.clone();
                    tokio::spawn(async move {
                        if let Err(e) = handle(stream, &backend).await {
                            tracing::warn!("connection error: {e:#}");
                        }
                    });
                }
                Err(e) => tracing::warn!("accept failed: {e}"),
            }
        }
    }
    let _ = std::fs::remove_file(&socket);
    Ok(())
}

fn bind(path: &Path) -> Result<UnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("removing stale {}", path.display()))
        }
        _ => {}
    }
    let listener =
        UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    Ok(listener)
}

async fn handle(stream: UnixStream, backend: &Backend) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read.take(MAX_REQUEST_BYTES as u64));
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .context("client sent nothing")??;
    let response = match serde_json::from_str::<Request>(line.trim()) {
        Ok(req) => {
            if !matches!(
                req,
                Request::List
                    | Request::Sync {
                        sync: SyncRequest::Status
                    }
            ) {
                tracing::info!(action = %req, "request");
            }
            match backend {
                Backend::Real(m) => m.perform(req).await,
                Backend::Mock(m) => m.perform(req),
            }
        }
        // Don't echo the parse error's context: a bad unlock could hold the key.
        Err(_) => Response::Error {
            message: "invalid request".into(),
        },
    };
    let mut out = serde_json::to_vec(&response)?;
    out.push(b'\n');
    write.write_all(&out).await?;
    write.shutdown().await?;
    Ok(())
}
