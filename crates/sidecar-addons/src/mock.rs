//! `--mock`: pretends, for working on the dashboard without Podman or root.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sidecar_addons::manifest::Manifest;
use sidecar_addons::proto::{Overview, Request, Response, Review, State};
use sidecar_addons::sync::{
    Connection, Engine, Kind, State as SyncState, Status, SyncRequest, SyncResponse,
};

use crate::manager::{describe, Installed};

#[derive(Default)]
pub struct Mock(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    unlocked: bool,
    installed: BTreeMap<String, (Installed, Instant)>,
    kept: Vec<String>,
    from_file: BTreeMap<String, Manifest>,
    sync: MockSync,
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
                            Some((i, _))
                                if !m.unlocked && !(i.keep_running && !a.locks_with_vault) =>
                            {
                                State::Stopped
                            }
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
            Request::Unlock { .. } => {
                m.unlocked = true;
                m.sync.status.open = true;
            }
            Request::Lock => {
                m.unlocked = false;
                m.sync.status.open = m.sync.status.keep_running;
            }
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
            Request::Sync { sync } => return m.sync.perform(sync),
            Request::Install { .. } => {
                return Response::Error {
                    message: "there's no add-on by that name".into(),
                }
            }
        }
        Response::Done
    }
}

/// Sync, pretended: connections work at once, except a server called `offline`. A folder name
/// with `many` in it is held, one with `lost` needs to start over.
#[derive(Default)]
struct MockSync {
    status: Status,
    since: Option<Instant>,
    waiting: Option<Box<sidecar_addons::sync::NewConnection>>,
}

impl MockSync {
    fn add(&mut self, c: &sidecar_addons::sync::NewConnection) -> Response {
        let checked = match c.check("/private", "c1", || "A".repeat(32)) {
            Ok(c) => c,
            Err(message) => return Response::Error { message },
        };
        if c.host == "offline" {
            return Response::Error {
                message: "Can't reach the server right now.".into(),
            };
        }
        let (state, message) = if c.folder.contains("many") {
            (SyncState::Held, Some("120 of 300 files were deleted at the other end. Nothing was deleted here on Sidecar yet.".to_string()))
        } else if c.folder.contains("lost") {
            (
                SyncState::Unsure,
                Some("Sidecar can't tell what changed since the last sync.".to_string()),
            )
        } else {
            (SyncState::Idle, None)
        };
        self.status.connections.push(Connection {
            id: format!("c{}", self.status.connections.len() + 1),
            name: checked.name,
            kind: c.kind,
            place: checked.place,
            encrypted: c.encrypt,
            state,
            message,
            last_ok: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs() - 240),
            files: 1284,
            done_bytes: 0,
            total_bytes: 0,
            conflicts: if c.kind == Kind::Ssh {
                vec!["Trip/Packing list.conflict1.md".into()]
            } else {
                Vec::new()
            },
            conflict_count: u64::from(c.kind == Kind::Ssh),
        });
        Response::Done
    }

    fn perform(&mut self, req: SyncRequest) -> Response {
        let is = |r| Response::Sync { sync: Box::new(r) };
        match req {
            SyncRequest::Status => {
                if self.status.engine == Engine::Downloading
                    && self
                        .since
                        .is_some_and(|t| t.elapsed() > Duration::from_secs(3))
                {
                    self.status.engine = Engine::Ready;
                }
                return is(SyncResponse::Status(self.status.clone()));
            }
            SyncRequest::TurnOn => {
                self.status.engine = Engine::Downloading;
                self.status.every_minutes = sidecar_addons::sync::DEFAULT_INTERVAL;
                self.status.public_key =
                    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPretendPretendPretendPretendPretendPretend12 sidecar".into();
                self.since = Some(Instant::now());
            }
            SyncRequest::TurnOff => self.status.engine = Engine::Off,
            SyncRequest::CheckServer { .. } => {
                return is(SyncResponse::Server {
                    fingerprint: "SHA256:uNiVztksCsDhcc0u9e8BrMlUaZl9V3Hc0QxXW6Ue1jk".into(),
                })
            }
            SyncRequest::Connect { connection } => return self.add(&connection),
            SyncRequest::SignIn { connection } => {
                if let Err(message) = connection.check("/private", "c1", String::new) {
                    return Response::Error { message };
                }
                self.waiting = Some(connection);
                return is(SyncResponse::Open {
                    url: "https://example.com/sign-in".into(),
                });
            }
            SyncRequest::FinishSignIn { address } => {
                if let Err(message) = sidecar_addons::sync::sign_in_answer(&address) {
                    return Response::Error { message };
                }
                if let Some(c) = self.waiting.take() {
                    return self.add(&c);
                }
            }
            SyncRequest::SyncNow { id, .. } | SyncRequest::StartOver { id } => {
                for c in self.status.connections.iter_mut().filter(|c| c.id == id) {
                    (c.state, c.message) = (SyncState::Idle, None);
                }
            }
            SyncRequest::Disconnect { id, delete_files } => {
                if let Some(i) = self.status.connections.iter().position(|c| c.id == id) {
                    let c = self.status.connections.remove(i);
                    if !delete_files {
                        self.status.leftovers.push(c.name);
                    }
                }
            }
            SyncRequest::DeleteLeftover { name } => self.status.leftovers.retain(|n| *n != name),
            SyncRequest::ShowKey { .. } => {
                return is(SyncResponse::Key {
                    key: "ABCD2345".repeat(4),
                })
            }
            SyncRequest::SetOptions {
                every_minutes,
                keep_running,
            } => {
                let s = &mut self.status;
                s.every_minutes = every_minutes.unwrap_or(s.every_minutes);
                s.keep_running = keep_running.unwrap_or(s.keep_running);
            }
        }
        Response::Done
    }
}
