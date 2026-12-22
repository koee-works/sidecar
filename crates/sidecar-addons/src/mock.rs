//! `--mock`: pretends, for working on the dashboard without Podman or root.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sidecar_addons::manifest::Manifest;
use sidecar_addons::proto::{Overview, Request, Response, Review, State};

use crate::manager::{describe, Installed};

#[derive(Default)]
pub struct Mock(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    unlocked: bool,
    installed: BTreeMap<String, (Installed, Instant)>,
    kept: Vec<String>,
    from_file: BTreeMap<String, Manifest>,
}

impl Mock {
    pub fn perform(&self, req: Request) -> Response {
        let mut m = self.0.lock().unwrap();
        let own: Vec<_> = m.from_file.keys().cloned().collect();
        let mut all = sidecar_addons::catalog();
        all.extend(m.from_file.values().cloned());
        let known = |id: &str| all.iter().any(|m| m.id == id);
        match req {
            Request::List => {
                let addons = all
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
                        let kept = m.kept.contains(&a.id);
                        describe(
                            a,
                            own.contains(&a.id),
                            entry.map(|e| &e.0),
                            state,
                            None,
                            kept,
                        )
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
            Request::ReviewFile { file } | Request::InstallFile { file }
                if Manifest::parse(&file).is_err() =>
            {
                return Response::Error {
                    message: format!(
                        "this file isn't a valid add-on: {}",
                        Manifest::parse(&file).unwrap_err()
                    ),
                }
            }
            Request::ReviewFile { file } => {
                let new = Manifest::parse(&file).expect("checked above");
                let kept = m.kept.contains(&new.id);
                let before = m.from_file.get(&new.id).map(|old| {
                    let entry = m.installed.get(&old.id).map(|e| &e.0);
                    describe(old, true, entry, State::Stopped, None, kept)
                });
                return Response::Review(Box::new(Review {
                    addon: describe(&new, true, None, State::Available, None, kept),
                    before,
                }));
            }
            Request::InstallFile { file } => {
                let new = Manifest::parse(&file).expect("checked above");
                m.kept.retain(|k| *k != new.id);
                m.installed
                    .insert(new.id.clone(), (Installed::default(), Instant::now()));
                m.from_file.insert(new.id.clone(), new);
            }
            Request::Remove { id, delete_data } => {
                let was = m.installed.remove(&id).is_some();
                if delete_data {
                    m.kept.retain(|k| *k != id);
                    m.from_file.remove(&id);
                } else if was {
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
