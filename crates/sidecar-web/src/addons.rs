//! Add-ons as seen from the web app: talking to the manager, keeping it in step with the
//! vault, and the folders the owner fills from the Files page (docs/addons.md).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use sidecar_addons::manifest::{valid_folder_name, valid_id, Manifest};
use sidecar_addons::proto::{Overview, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::AppState;

/// Stopping an add-on and closing its folder can take a while.
const TIMEOUT: Duration = Duration::from_secs(90);
/// How often to check that add-ons and vault agree, besides on every change.
const CHECK_EVERY: Duration = Duration::from_secs(20);

pub struct Addons {
    socket: PathBuf,
    /// Holds `<id>/folders/<name>`, encrypted per add-on.
    data: PathBuf,
    /// `<id>.apps.<domain>` serves an add-on's page.
    domain: Option<String>,
    catalog: Vec<Manifest>,
}

pub enum CallError {
    /// The manager refused, with a reason for the owner.
    Refused(String),
    Unavailable(String),
}

impl Addons {
    pub fn new(socket: PathBuf, data: PathBuf, domain: Option<String>) -> Self {
        Addons {
            socket,
            data,
            domain,
            catalog: sidecar_addons::catalog(),
        }
    }

    pub fn from_env() -> Result<Self> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let domain = var("SIDECAR_DOMAIN");
        if let Some(d) = &domain {
            // It ends up in the Content-Security-Policy.
            if !d
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b))
            {
                bail!("SIDECAR_DOMAIN must be a plain hostname");
            }
        }
        Ok(Self::new(
            var("SIDECAR_ADDONS_SOCKET")
                .unwrap_or_else(|| sidecar_addons::proto::DEFAULT_SOCKET_PATH.into())
                .into(),
            var("SIDECAR_ADDONS_DATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(sidecar_addons::STATE_DIR).join("data")),
            domain,
        ))
    }

    pub fn domain(&self) -> Option<&str> {
        self.domain.as_deref()
    }

    pub fn page_url(&self, id: &str) -> Option<String> {
        self.domain
            .as_ref()
            .map(|d| format!("https://{id}.apps.{d}/"))
    }

    /// A folder the owner may fill. `None` when there's no such folder. The catalog's are known
    /// before they exist; an add-on from a file has the ones the manager made for it.
    pub fn folder(&self, id: &str, name: &str) -> Option<PathBuf> {
        if !valid_id(id) || !valid_folder_name(name) {
            return None;
        }
        let path = self.data.join(id).join("folders").join(name);
        let in_catalog = self
            .catalog
            .iter()
            .any(|m| m.id == id && m.folders.iter().any(|f| f.name == name));
        (in_catalog || path.is_dir()).then_some(path)
    }

    pub async fn call(&self, req: &Request) -> Result<Response, CallError> {
        match tokio::time::timeout(TIMEOUT, self.exchange(req)).await {
            Err(_) => Err(CallError::Unavailable("no answer in time".into())),
            Ok(Err(e)) => Err(CallError::Unavailable(e.to_string())),
            Ok(Ok(Response::Error { message })) => Err(CallError::Refused(message)),
            Ok(Ok(r)) => Ok(r),
        }
    }

    pub async fn overview(&self) -> Result<Overview, CallError> {
        match self.call(&Request::List).await? {
            Response::Addons(o) => Ok(o),
            _ => Err(CallError::Unavailable("unexpected answer".into())),
        }
    }

    async fn exchange(&self, req: &Request) -> std::io::Result<Response> {
        let mut stream = UnixStream::connect(&self.socket).await?;
        let mut line = serde_json::to_vec(req)?;
        line.push(b'\n');
        stream.write_all(&line).await?;
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer).await?;
        Ok(serde_json::from_str(answer.trim())?)
    }
}

/// Tells the manager when the vault opens and locks, for as long as the app runs. Also checks
/// now and then, in case the manager restarted or a message got lost.
pub async fn follow_vault(state: Arc<AppState>) {
    let mut locks = state.vault.lock_events();
    let mut unlocks = state.vault.unlock_events();
    let mut lock_unfinished = false;
    loop {
        // Events that arrive from here on trigger another round.
        locks.mark_unchanged();
        unlocks.mark_unchanged();
        let key = state.vault.addon_key();
        // The manager isn't running in development, and may still be starting after a boot.
        if let Ok(o) = state.addons.overview().await {
            match key {
                Some(key) if !o.unlocked => {
                    let req = Request::Unlock {
                        key: key.to_string(),
                    };
                    report("unlock", state.addons.call(&req).await);
                }
                None if o.unlocked || lock_unfinished => {
                    lock_unfinished = !report("lock", state.addons.call(&Request::Lock).await);
                }
                Some(_) => lock_unfinished = false,
                None => {}
            }
        }
        tokio::select! {
            _ = locks.changed() => {}
            _ = unlocks.changed() => {}
            _ = tokio::time::sleep(CHECK_EVERY) => {}
        }
    }
}

fn report(what: &str, r: Result<Response, CallError>) -> bool {
    match r {
        Ok(_) => true,
        Err(CallError::Refused(e) | CallError::Unavailable(e)) => {
            tracing::error!("could not {what} add-ons: {e}");
            false
        }
    }
}
