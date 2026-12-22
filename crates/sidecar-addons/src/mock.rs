//! `--mock`: pretends, for working on the dashboard without Podman or root.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sidecar_addons::proto::{Overview, Request, Response, State};

use crate::manager::{describe, Installed};

#[derive(Default)]
pub struct Mock(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    unlocked: bool,
    installed: BTreeMap<String, (Installed, Instant)>,
    kept: Vec<String>,
}

impl Mock {
    pub fn perform(&self, req: Request) -> Response {
        let mut m = self.0.lock().unwrap();
        let known = |id: &str| sidecar_addons::catalog().iter().any(|m| m.id == id);
        match req {
            Request::List => {
                let addons = sidecar_addons::catalog()
                    .iter()
                    .map(|a| {
                        let entry = m.installed.get(&a.id);
                        let state = match entry {
                            None => State::Available,
                            Some((_, at)) if at.elapsed() < Duration::from_secs(4) => {
                                State::Installing
                            }
                            Some((i, _)) if !m.unlocked && !i.keep_running => State::Stopped,
                            Some(_) => State::Running,
                        };
                        describe(a, entry.map(|e| &e.0), state, None, m.kept.contains(&a.id))
                    })
                    .collect();
                return Response::Addons(Overview {
                    unlocked: m.unlocked,
                    memory_limits: true,
                    addons,
                });
            }
            Request::Unlock { .. } => m.unlocked = true,
            Request::Lock => m.unlocked = false,
            Request::Install { id } if known(&id) => {
                m.kept.retain(|k| *k != id);
                m.installed
                    .insert(id, (Installed::default(), Instant::now()));
            }
            Request::Remove { id, delete_data } => {
                m.installed.remove(&id);
                if !delete_data {
                    m.kept.push(id);
                }
            }
            Request::SetOptions {
                id,
                settings,
                keep_running,
            } => {
                if let Some((i, _)) = m.installed.get_mut(&id) {
                    i.settings.extend(settings);
                    i.keep_running = keep_running.unwrap_or(i.keep_running);
                }
            }
            Request::Install { .. } => {
                return Response::Error {
                    message: "there's no add-on by that name".into(),
                }
            }
        }
        Response::Done
    }
}
