//! Apply, confirm, or roll back.
//!
//! Any change that could cut the browser off from the Pi (joining Wi-Fi, turning on a VPN,
//! picking an exit node) goes through a [`ChangeManager`]:
//!
//! 1. The helper takes a snapshot first. For NetworkManager that is a *checkpoint*
//!    (`CheckpointCreate` with a rollback timeout), which NetworkManager itself rolls back if
//!    the helper dies. For tailscaled it is the previous preferences.
//! 2. It applies the change and registers it here with a random token.
//! 3. The browser, once it can still reach the dashboard, sends the id and token back. The
//!    helper then commits (`CheckpointDestroy`).
//! 4. If no confirmation arrives before the deadline, [`ChangeManager::take_expired`] hands
//!    the snapshot back and the helper restores it (`CheckpointRollback`).
//!
//! One change at a time: a second one is refused until the first is settled, so rollbacks
//! never interleave.
//!
//! This type holds no I/O; it is generic over whatever the helper uses as a snapshot handle.

use std::time::{Duration, Instant};

use sidecar_proto::PendingChange;

pub const DEFAULT_CONFIRM_WINDOW: Duration = Duration::from_secs(60);
/// Extra time given to NetworkManager's own rollback timer, so the helper normally rolls back
/// first and NM's timer only fires if the helper is gone.
pub const BACKSTOP_MARGIN: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeError {
    /// Another change is still waiting for confirmation.
    Busy {
        pending: String,
    },
    /// No pending change with that id (already confirmed, rolled back or expired).
    NotFound,
    WrongToken,
}

impl std::fmt::Display for ChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChangeError::Busy { pending } => write!(
                f,
                "another change is waiting for confirmation ({pending}); confirm or undo it first"
            ),
            ChangeError::NotFound => {
                write!(
                    f,
                    "that change is no longer pending (it may have been rolled back)"
                )
            }
            ChangeError::WrongToken => write!(f, "confirmation token does not match"),
        }
    }
}

impl std::error::Error for ChangeError {}

#[derive(Debug)]
struct Pending<H> {
    id: u64,
    token: String,
    description: String,
    deadline: Instant,
    handle: H,
}

#[derive(Debug)]
pub struct ChangeManager<H> {
    pending: Option<Pending<H>>,
    next_id: u64,
    window: Duration,
}

impl<H> Default for ChangeManager<H> {
    fn default() -> Self {
        Self::new(DEFAULT_CONFIRM_WINDOW)
    }
}

impl<H> ChangeManager<H> {
    pub fn new(window: Duration) -> Self {
        ChangeManager {
            pending: None,
            next_id: 1,
            window,
        }
    }

    pub fn window(&self) -> Duration {
        self.window
    }

    /// Checks that a new change may start. Call before taking a snapshot.
    pub fn check_free(&self) -> Result<(), ChangeError> {
        match &self.pending {
            Some(p) => Err(ChangeError::Busy {
                pending: p.description.clone(),
            }),
            None => Ok(()),
        }
    }

    /// Registers an applied change. `token` must be unguessable (the helper reads it from
    /// the OS random source). Returns what to tell the caller, token included.
    pub fn register(
        &mut self,
        now: Instant,
        description: impl Into<String>,
        token: String,
        handle: H,
    ) -> Result<PendingChange, (ChangeError, H)> {
        if let Err(e) = self.check_free() {
            return Err((e, handle));
        }
        let id = self.next_id;
        self.next_id += 1;
        let description = description.into();
        self.pending = Some(Pending {
            id,
            token: token.clone(),
            description: description.clone(),
            deadline: now + self.window,
            handle,
        });
        Ok(PendingChange {
            id,
            token: Some(token),
            description,
            rollback_in_secs: self.window.as_secs(),
        })
    }

    /// The pending change, without its token, for status displays.
    pub fn current(&self, now: Instant) -> Option<PendingChange> {
        self.pending.as_ref().map(|p| PendingChange {
            id: p.id,
            token: None,
            description: p.description.clone(),
            rollback_in_secs: p.deadline.saturating_duration_since(now).as_secs(),
        })
    }

    /// Confirms a change. On success the caller commits the returned handle.
    pub fn confirm(&mut self, now: Instant, id: u64, token: &str) -> Result<H, ChangeError> {
        let p = match &self.pending {
            Some(p) if p.id == id && now < p.deadline => p,
            _ => return Err(ChangeError::NotFound),
        };
        if !constant_time_eq(p.token.as_bytes(), token.as_bytes()) {
            return Err(ChangeError::WrongToken);
        }
        Ok(self.pending.take().unwrap().handle)
    }

    /// Cancels a change early. The caller rolls back the returned handle.
    pub fn cancel(&mut self, id: u64) -> Result<H, ChangeError> {
        match &self.pending {
            Some(p) if p.id == id => Ok(self.pending.take().unwrap().handle),
            _ => Err(ChangeError::NotFound),
        }
    }

    /// Returns the change to roll back if its deadline passed.
    pub fn take_expired(&mut self, now: Instant) -> Option<(u64, H)> {
        match &self.pending {
            Some(p) if now >= p.deadline => {
                let p = self.pending.take().unwrap();
                Some((p.id, p.handle))
            }
            _ => None,
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Encodes random bytes as a URL-safe token (hex).
pub fn token_from_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn confirm_with_right_token() {
        let t0 = Instant::now();
        let mut m = ChangeManager::new(secs(60));
        let p = m.register(t0, "join Cafe", "abc".into(), 7u32).unwrap();
        assert_eq!(p.id, 1);
        assert_eq!(p.token.as_deref(), Some("abc"));
        assert_eq!(m.current(t0 + secs(20)).unwrap().rollback_in_secs, 40);
        assert_eq!(m.current(t0).unwrap().token, None);
        assert_eq!(
            m.confirm(t0 + secs(5), 1, "nope"),
            Err(ChangeError::WrongToken)
        );
        assert_eq!(
            m.confirm(t0 + secs(5), 2, "abc"),
            Err(ChangeError::NotFound)
        );
        assert_eq!(m.confirm(t0 + secs(5), 1, "abc"), Ok(7));
        assert!(m.current(t0).is_none());
        assert_eq!(m.take_expired(t0 + secs(100)), None);
    }

    #[test]
    fn one_at_a_time() {
        let t0 = Instant::now();
        let mut m = ChangeManager::new(secs(60));
        m.register(t0, "first", "a".into(), 1u32).unwrap();
        assert!(matches!(m.check_free(), Err(ChangeError::Busy { .. })));
        let (e, h) = m.register(t0, "second", "b".into(), 2u32).unwrap_err();
        assert!(matches!(e, ChangeError::Busy { pending } if pending == "first"));
        assert_eq!(h, 2, "the handle comes back so the caller can roll it back");
    }

    #[test]
    fn expiry_rolls_back_and_late_confirm_fails() {
        let t0 = Instant::now();
        let mut m = ChangeManager::new(secs(60));
        m.register(t0, "vpn up", "t".into(), "cp1").unwrap();
        assert_eq!(m.take_expired(t0 + secs(59)), None);
        assert_eq!(m.confirm(t0 + secs(60), 1, "t"), Err(ChangeError::NotFound));
        assert_eq!(m.take_expired(t0 + secs(60)), Some((1, "cp1")));
        assert_eq!(m.take_expired(t0 + secs(61)), None);
        // Ids keep counting up.
        let p = m
            .register(t0 + secs(70), "again", "u".into(), "cp2")
            .unwrap();
        assert_eq!(p.id, 2);
    }

    #[test]
    fn cancel() {
        let t0 = Instant::now();
        let mut m = ChangeManager::new(secs(60));
        m.register(t0, "x", "t".into(), 9u8).unwrap();
        assert_eq!(m.cancel(5), Err(ChangeError::NotFound));
        assert_eq!(m.cancel(1), Ok(9));
        assert!(m.check_free().is_ok());
    }

    #[test]
    fn token_hex() {
        assert_eq!(token_from_bytes(&[0, 255, 16]), "00ff10");
    }
}
