//! Clipboard shelf and open-on-host link queue.
//!
//! The shelf holds a few text snippets in memory so text can move between the host's
//! clipboard and Sidecar: the page pastes into it (the browser asks the host user), and
//! copies out of it (one click, a user gesture). Snippets live in RAM only and vanish on
//! restart, so nothing copied from a borrowed computer lands on the disk by accident.
//!
//! The link queue lets Sidecar ask the host to open a web page: a Tailscale sign-in link, a
//! link inside a note, a page an add-on wants shown. The Pi never opens anything by itself;
//! the page shows the link and the host user clicks it, which is also the only way past
//! popup blockers.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::broadcast;

pub const MAX_CLIP_BYTES: usize = 256 * 1024;
pub const SHELF_SIZE: usize = 20;
pub const MAX_URL_BYTES: usize = 2048;
pub const PENDING_LINKS: usize = 10;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Clip {
    pub id: u64,
    pub text: String,
    pub created_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkRequest {
    pub id: u64,
    pub url: String,
    /// The part the host user should check before clicking.
    pub host: String,
    /// Who asked, such as "Tailscale" or "Notes".
    pub from: String,
    pub created_unix: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostEvent {
    OpenLink(LinkRequest),
    LinkDone {
        id: u64,
    },
    ClipsChanged,
    FilesChanged,
    /// LocalSend was switched, or an offer arrived or was answered.
    LocalSendChanged,
    /// The host was unplugged (link down for a few seconds after being up). Listeners lock
    /// the vault and end sign-in sessions.
    Unplugged,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ShelfError {
    Empty,
    TooLong,
    BadUrl(&'static str),
}

impl std::fmt::Display for ShelfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ShelfError::Empty => write!(f, "There's nothing to save."),
            ShelfError::TooLong => write!(f, "That's too long for the clipboard shelf."),
            ShelfError::BadUrl(why) => write!(f, "That link can't be opened: {why}."),
        }
    }
}

/// Accept only plain http(s) links without embedded credentials.
pub fn check_url(raw: &str) -> Result<url::Url, ShelfError> {
    if raw.len() > MAX_URL_BYTES {
        return Err(ShelfError::BadUrl("it is too long"));
    }
    let u =
        url::Url::parse(raw.trim()).map_err(|_| ShelfError::BadUrl("it isn't a web address"))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(ShelfError::BadUrl("only http and https links are allowed"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(ShelfError::BadUrl("it contains a user name or password"));
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err(ShelfError::BadUrl("it has no host"));
    }
    Ok(u)
}

pub struct Shelf {
    inner: Mutex<Inner>,
    events: broadcast::Sender<HostEvent>,
}

struct Inner {
    next_id: u64,
    clips: VecDeque<Clip>,
    links: VecDeque<LinkRequest>,
}

impl Default for Shelf {
    fn default() -> Self {
        Self::new()
    }
}

impl Shelf {
    pub fn new() -> Self {
        Shelf {
            inner: Mutex::new(Inner {
                next_id: 1,
                clips: VecDeque::new(),
                links: VecDeque::new(),
            }),
            events: broadcast::channel(64).0,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HostEvent> {
        self.events.subscribe()
    }

    pub fn notify(&self, e: HostEvent) {
        let _ = self.events.send(e);
    }

    pub fn clips(&self) -> Vec<Clip> {
        self.inner.lock().unwrap().clips.iter().cloned().collect()
    }

    pub fn add_clip(&self, text: String) -> Result<Clip, ShelfError> {
        if text.trim().is_empty() {
            return Err(ShelfError::Empty);
        }
        if text.len() > MAX_CLIP_BYTES {
            return Err(ShelfError::TooLong);
        }
        let clip = {
            let mut g = self.inner.lock().unwrap();
            // Pasting the same thing twice just moves it to the top.
            g.clips.retain(|c| c.text != text);
            let clip = Clip {
                id: g.next_id,
                text,
                created_unix: now(),
            };
            g.next_id += 1;
            g.clips.push_front(clip.clone());
            g.clips.truncate(SHELF_SIZE);
            clip
        };
        self.notify(HostEvent::ClipsChanged);
        Ok(clip)
    }

    pub fn remove_clip(&self, id: u64) -> bool {
        let removed = {
            let mut g = self.inner.lock().unwrap();
            let before = g.clips.len();
            g.clips.retain(|c| c.id != id);
            g.clips.len() != before
        };
        if removed {
            self.notify(HostEvent::ClipsChanged);
        }
        removed
    }

    pub fn clear_clips(&self) {
        self.inner.lock().unwrap().clips.clear();
        self.notify(HostEvent::ClipsChanged);
    }

    /// Ask the host to open a link. Other parts of Sidecar call this directly.
    pub fn open_link(&self, raw: &str, from: &str) -> Result<LinkRequest, ShelfError> {
        let u = check_url(raw)?;
        let from: String = from.chars().filter(|c| !c.is_control()).take(40).collect();
        let req = {
            let mut g = self.inner.lock().unwrap();
            let req = LinkRequest {
                id: g.next_id,
                host: u.host_str().unwrap_or_default().to_string(),
                url: u.to_string(),
                from: if from.is_empty() {
                    "Sidecar".into()
                } else {
                    from
                },
                created_unix: now(),
            };
            g.next_id += 1;
            g.links.push_back(req.clone());
            while g.links.len() > PENDING_LINKS {
                g.links.pop_front();
            }
            req
        };
        self.notify(HostEvent::OpenLink(req.clone()));
        Ok(req)
    }

    pub fn pending_links(&self) -> Vec<LinkRequest> {
        self.inner.lock().unwrap().links.iter().cloned().collect()
    }

    /// Forget every pending link (used on unplug).
    pub fn clear_links(&self) {
        let ids: Vec<u64> = {
            let mut g = self.inner.lock().unwrap();
            g.links.drain(..).map(|l| l.id).collect()
        };
        for id in ids {
            self.notify(HostEvent::LinkDone { id });
        }
    }

    /// The host opened or dismissed a link.
    pub fn finish_link(&self, id: u64) -> bool {
        let removed = {
            let mut g = self.inner.lock().unwrap();
            let before = g.links.len();
            g.links.retain(|l| l.id != id);
            g.links.len() != before
        };
        if removed {
            self.notify(HostEvent::LinkDone { id });
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_checked() {
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,hi",
            "https://user:pw@example.com/",
            "not a url",
            "http://",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
        assert_eq!(
            check_url(" https://login.tailscale.com/a/abc ")
                .unwrap()
                .host_str(),
            Some("login.tailscale.com")
        );
        assert!(check_url(&format!("https://e.com/{}", "a".repeat(2100))).is_err());
    }

    #[test]
    fn shelf_dedupes_caps_and_announces() {
        let s = Shelf::new();
        let mut rx = s.subscribe();
        s.add_clip("one".into()).unwrap();
        s.add_clip("two".into()).unwrap();
        s.add_clip("one".into()).unwrap();
        let texts: Vec<_> = s.clips().into_iter().map(|c| c.text).collect();
        assert_eq!(texts, ["one", "two"]);
        assert!(matches!(rx.try_recv(), Ok(HostEvent::ClipsChanged)));
        for i in 0..30 {
            s.add_clip(format!("c{i}")).unwrap();
        }
        assert_eq!(s.clips().len(), SHELF_SIZE);
        assert_eq!(s.add_clip("  ".into()), Err(ShelfError::Empty));
        assert_eq!(
            s.add_clip("x".repeat(MAX_CLIP_BYTES + 1)),
            Err(ShelfError::TooLong)
        );
    }

    #[test]
    fn links_queue_and_finish() {
        let s = Shelf::new();
        let mut rx = s.subscribe();
        let l = s.open_link("https://example.com/x", "Notes\u{7}").unwrap();
        assert_eq!((l.host.as_str(), l.from.as_str()), ("example.com", "Notes"));
        assert!(matches!(rx.try_recv(), Ok(HostEvent::OpenLink(_))));
        assert_eq!(s.pending_links().len(), 1);
        assert!(s.finish_link(l.id));
        assert!(!s.finish_link(l.id));
        assert!(s.pending_links().is_empty());
        for i in 0..15 {
            s.open_link(&format!("https://e.com/{i}"), "").unwrap();
        }
        assert_eq!(s.pending_links().len(), PENDING_LINKS);
    }
}
