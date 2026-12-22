//! Software updates. The work is done by `sidecar-update` in its own systemd units, which
//! the helper only starts; the status is read from the files it leaves.

use std::sync::Mutex;
use std::time::Instant;

use anyhow::{bail, Result};
use sidecar_proto::{Request, Response, UpdateOffer, UpdateOutcome, UpdatePhase, UpdateStatus};
use sidecar_update::{paths::Paths, state};

fn paths() -> Paths {
    Paths::new("/")
}

pub fn status() -> UpdateStatus {
    state::status(&paths())
}

/// The status, or why nothing can be started now.
fn ready() -> Result<UpdateStatus> {
    let s = status();
    if !s.supported {
        bail!("this Sidecar was installed from source; update it with deploy/install.sh");
    }
    match s.phase {
        UpdatePhase::Idle => Ok(s),
        UpdatePhase::Trial => {
            bail!("the last update is still being checked; try again in a few minutes")
        }
        _ => bail!("a check or an update is already running"),
    }
}

pub async fn check() -> Result<Response> {
    ready()?;
    crate::power::start("sidecar-update-check.service").await?;
    Ok(Response::Done)
}

pub async fn install() -> Result<Response> {
    if ready()?.available.is_none() {
        bail!("there's no update to install; check for updates first");
    }
    crate::power::start("sidecar-update-install.service").await?;
    Ok(Response::Done)
}

pub fn set_auto_check(on: bool) -> Result<Response> {
    state::set_auto_check(&paths(), on)?;
    Ok(Response::UpdateStatus(status()))
}

/// `--mock`: a check that finds a version, and an install that takes a few seconds.
#[derive(Default)]
pub struct Mock(Mutex<MockState>);

#[derive(Default)]
struct MockState {
    no_auto_check: bool,
    found: bool,
    checking: Option<Instant>,
    installing: Option<Instant>,
}

impl Mock {
    pub fn perform(&self, req: &Request) -> Response {
        const NEXT: &str = "v9.9.9";
        let mut m = self.0.lock().unwrap();
        match req {
            Request::UpdateCheck => {
                m.checking = Some(Instant::now());
                return Response::Done;
            }
            Request::UpdateInstall if !m.found => {
                return Response::error("there's no update to install; check for updates first");
            }
            Request::UpdateInstall => {
                m.installing = Some(Instant::now());
                return Response::Done;
            }
            Request::UpdateAutoCheck { on } => m.no_auto_check = !on,
            _ => {}
        }
        let mut s = UpdateStatus {
            current: concat!("v", env!("CARGO_PKG_VERSION")).into(),
            supported: true,
            auto_check: !m.no_auto_check,
            ..Default::default()
        };
        match m.checking.map(|t| t.elapsed().as_secs()) {
            Some(0..=1) => s.phase = UpdatePhase::Checking,
            Some(_) => {
                m.found = true;
                s.checked_at = Some(state::now());
            }
            None => {}
        }
        match m.installing.map(|t| t.elapsed().as_secs()) {
            Some(n @ 0..=4) => {
                s.phase = UpdatePhase::Downloading;
                s.progress = Some(n as u8 * 20);
            }
            Some(5..=7) => s.phase = UpdatePhase::Installing,
            Some(8..=9) => s.phase = UpdatePhase::Restarting,
            Some(10..=14) => {
                s.current = NEXT.into();
                s.phase = UpdatePhase::Trial;
            }
            Some(_) => {
                s.last = Some(UpdateOutcome {
                    from: s.current.clone(),
                    to: NEXT.into(),
                    ok: true,
                    reason: None,
                    at: state::now(),
                });
                s.current = NEXT.into();
            }
            None => {}
        }
        if m.found && s.current != NEXT {
            s.available = Some(UpdateOffer {
                version: NEXT.into(),
                size: 31_000_000,
                url: "https://github.com/koee-works/sidecar/releases".into(),
            });
        }
        Response::UpdateStatus(s)
    }
}
