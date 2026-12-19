//! `sidecar-hostlink`: everything between Sidecar and the computer it is plugged into.
//!
//! The host is treated like a peripheral that installs nothing. Every interaction goes
//! through the host's own browser, so the host user approves each one:
//!
//! | Interaction | How |
//! | :-- | :-- |
//! | Files host → Sidecar | browser file picker or drag and drop, streamed `PUT` |
//! | Files Sidecar → host | ordinary download |
//! | Clipboard | page pastes into an in-memory shelf; copies out with one click |
//! | Printing | the file opens in a print view and the host's print dialog does the rest |
//! | Screen capture | `getDisplayMedia` in the page, saved into the transfer area |
//! | Open link on host | Sidecar queues a link; the page shows it and the user clicks it |
//!
//! Optional, for hosts that have the LocalSend app: a LocalSend-compatible receiver on the
//! USB link ([`localsend`]), off until switched on from the page.
//!
//! Clipboard, screen capture and folder upload need a secure context, so the page must be
//! served over trusted HTTPS (see `docs/host-connection.md`).
//!
//! Mount with [`HostLink::router`] inside the signed-in part of `sidecar-web`.

pub mod link;
pub mod localsend;
pub mod shelf;
pub mod transfer;

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::json;

pub use link::{HostState, LinkSources, LinkStatus};
pub use shelf::{HostEvent, Shelf};
pub use transfer::TransferStore;

const HOST_HTML: &str = include_str!("../static/host.html");
const HOST_JS: &str = include_str!("../static/host.js");
const HOST_CSS: &str = include_str!("../static/host.css");
const PRINT_HTML: &str = include_str!("../static/print.html");
const PRINT_JS: &str = include_str!("../static/print.js");

/// Shared state. Cheap to clone. Keep one per process and hand [`HostLink::shelf`] to any
/// part of Sidecar that wants to send a link to the host.
#[derive(Clone)]
pub struct HostLink {
    pub store: Arc<TransferStore>,
    pub shelf: Arc<Shelf>,
    pub link: Arc<LinkSources>,
    pub localsend: localsend::LocalSend,
    /// Lock and sign out when the host is unplugged (default on).
    pub lock_on_unplug: bool,
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

impl HostLink {
    pub fn new(store: TransferStore, link: LinkSources) -> Self {
        let cfg = localsend::LocalSendConfig {
            interface: link.interface.clone(),
            ..Default::default()
        };
        Self::with_localsend(store, link, cfg)
    }

    pub fn with_localsend(
        store: TransferStore,
        link: LinkSources,
        ls: localsend::LocalSendConfig,
    ) -> Self {
        let store = Arc::new(store);
        let shelf = Arc::new(Shelf::new());
        HostLink {
            localsend: localsend::LocalSend::new(ls, store.clone(), shelf.clone()),
            store,
            shelf,
            link: Arc::new(link),
            lock_on_unplug: true,
        }
    }

    /// Settings:
    /// - `SIDECAR_TRANSFER_DIR` (default `<data_dir>/transfer`)
    /// - `SIDECAR_TRANSFER_MAX_FILE_MB` (default 4096) and `SIDECAR_TRANSFER_MAX_TOTAL_MB`
    ///   (default 16384)
    /// - `SIDECAR_USB_INTERFACE` (default `usb0`)
    /// - `SIDECAR_HOSTLINK_MOCK=1` reports a fake connected host, for development off the Pi
    /// - `SIDECAR_LOCALSEND_ALIAS` (default `Sidecar`), `SIDECAR_LOCALSEND_PORT` (53317),
    ///   `SIDECAR_LOCALSEND=1` to start with the LocalSend receiver switched on
    /// - `SIDECAR_LOCK_ON_UNPLUG=0` to keep sessions alive when the cable is pulled
    pub fn from_env(data_dir: &std::path::Path) -> std::io::Result<Self> {
        let dir: PathBuf = std::env::var_os("SIDECAR_TRANSFER_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("transfer"));
        let mb = 1_000_000;
        let store = TransferStore::new(
            dir,
            env_u64("SIDECAR_TRANSFER_MAX_FILE_MB", 4096) * mb,
            env_u64("SIDECAR_TRANSFER_MAX_TOTAL_MB", 16384) * mb,
        );
        let iface = std::env::var("SIDECAR_USB_INTERFACE").unwrap_or_else(|_| "usb0".into());
        let link = if std::env::var("SIDECAR_HOSTLINK_MOCK").as_deref() == Ok("1") {
            let root =
                std::env::temp_dir().join(format!("sidecar-hostlink-mock-{}", std::process::id()));
            link::write_fixture(&root, "configured", true)?
        } else {
            LinkSources::for_interface(&iface)
        };
        let ls = localsend::LocalSendConfig {
            alias: std::env::var("SIDECAR_LOCALSEND_ALIAS").unwrap_or_else(|_| "Sidecar".into()),
            port: env_u64("SIDECAR_LOCALSEND_PORT", localsend::DEFAULT_PORT as u64) as u16,
            interface: iface,
        };
        let mut hl = Self::with_localsend(store, link, ls);
        hl.lock_on_unplug = std::env::var("SIDECAR_LOCK_ON_UNPLUG").as_deref() != Ok("0");
        if std::env::var("SIDECAR_LOCALSEND").as_deref() == Ok("1") {
            let _ = hl.localsend.configure(true, None);
        }
        Ok(hl)
    }

    /// Create the transfer folder, clear leftovers, and start the LocalSend supervisor
    /// (which listens only while switched on). Call once at startup, inside the runtime.
    pub async fn prepare(&self) -> std::io::Result<()> {
        self.store.prepare().await?;
        tokio::spawn(self.localsend.clone().supervise());
        if self.lock_on_unplug {
            tokio::spawn(
                self.clone()
                    .watch_unplug(Duration::from_secs(1), Duration::from_secs(2)),
            );
        }
        Ok(())
    }

    /// Watch the USB link. Once a host has been connected, losing it for `debounce` counts as
    /// an unplug: clear the clipboard shelf and pending links, switch LocalSend off, and send
    /// [`HostEvent::Unplugged`] so the web app locks the vault and ends sign-in sessions.
    ///
    /// "Lost" means anything but `connected`, including a host that suspends the bus (sleep,
    /// lid closed), which should lock too.
    pub async fn watch_unplug(self, poll: Duration, debounce: Duration) {
        let mut seen_up = false;
        let mut down_since: Option<tokio::time::Instant> = None;
        let mut tick = tokio::time::interval(poll);
        loop {
            tick.tick().await;
            let src = self.link.clone();
            let Ok(status) = tokio::task::spawn_blocking(move || link::read_status(&src)).await
            else {
                continue;
            };
            if status.state == HostState::Connected {
                seen_up = true;
                down_since = None;
                continue;
            }
            if !seen_up {
                continue;
            }
            let since = *down_since.get_or_insert_with(tokio::time::Instant::now);
            if since.elapsed() >= debounce {
                tracing::info!(state = ?status.state, "host unplugged: clearing and locking");
                self.on_unplug();
                seen_up = false;
                down_since = None;
            }
        }
    }

    fn on_unplug(&self) {
        self.shelf.clear_clips();
        self.shelf.clear_links();
        let _ = self.localsend.configure(false, None);
        self.shelf.notify(HostEvent::Unplugged);
    }

    /// Routes: the page at `/host/` and the API under `/api/host/`.
    pub fn router<S: Clone + Send + Sync + 'static>(self) -> Router<S> {
        Router::new()
            .route(
                "/host",
                get(|| async { axum::response::Redirect::permanent("/host/") }),
            )
            .route(
                "/host/",
                get(|| async { asset("text/html; charset=utf-8", HOST_HTML) }),
            )
            .route(
                "/host/host.js",
                get(|| async { asset("text/javascript; charset=utf-8", HOST_JS) }),
            )
            .route(
                "/host/host.css",
                get(|| async { asset("text/css; charset=utf-8", HOST_CSS) }),
            )
            .route(
                "/host/print",
                get(|| async { asset("text/html; charset=utf-8", PRINT_HTML) }),
            )
            .route(
                "/host/print.js",
                get(|| async { asset("text/javascript; charset=utf-8", PRINT_JS) }),
            )
            .route("/api/host/status", get(status))
            .route("/api/host/files", get(list_files))
            .route(
                "/api/host/files/{name}",
                get(download).put(upload).delete(delete_file),
            )
            .route(
                "/api/host/clips",
                get(list_clips).post(add_clip).delete(clear_clips),
            )
            .route("/api/host/clips/{id}", delete(remove_clip))
            .route("/api/host/links", get(list_links).post(add_link))
            .route("/api/host/links/{id}", delete(finish_link))
            .route("/api/host/events", get(events))
            .route("/api/host/localsend", get(ls_status).put(ls_configure))
            .route(
                "/api/host/localsend/offers/{id}",
                axum::routing::post(ls_decide),
            )
            .with_state(self)
    }
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, content_type)], body).into_response()
}

fn err(status: StatusCode, message: impl std::fmt::Display) -> Response {
    (status, Json(json!({ "error": message.to_string() }))).into_response()
}

impl IntoResponse for transfer::TransferError {
    fn into_response(self) -> Response {
        use transfer::TransferError as E;
        let status = match &self {
            E::BadName(_) => StatusCode::BAD_REQUEST,
            E::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            E::NotFound => StatusCode::NOT_FOUND,
            E::Interrupted(_) => StatusCode::BAD_REQUEST,
            E::Io(e) => {
                tracing::warn!("transfer: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        err(status, self)
    }
}

impl IntoResponse for shelf::ShelfError {
    fn into_response(self) -> Response {
        let status = match self {
            shelf::ShelfError::TooLong => StatusCode::PAYLOAD_TOO_LARGE,
            _ => StatusCode::BAD_REQUEST,
        };
        err(status, self)
    }
}

async fn status(State(hl): State<HostLink>, headers: HeaderMap) -> Response {
    let src = hl.link.clone();
    let link = tokio::task::spawn_blocking(move || link::read_status(&src))
        .await
        .expect("link status task");
    let via = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    Json(json!({ "link": link, "via": via })).into_response()
}

async fn list_files(State(hl): State<HostLink>) -> Response {
    match hl.store.list().await {
        Ok(files) => {
            let used: u64 = files.iter().map(|f| f.size).sum();
            Json(json!({
                "files": files,
                "used_bytes": used,
                "max_file_bytes": hl.store.max_file_bytes,
                "max_total_bytes": hl.store.max_total_bytes,
            }))
            .into_response()
        }
        Err(e) => transfer::TransferError::Io(e).into_response(),
    }
}

async fn upload(State(hl): State<HostLink>, Path(name): Path<String>, req: Request) -> Response {
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let body = req.into_body().into_data_stream();
    match hl.store.put(&name, declared, body).await {
        Ok(entry) => {
            hl.shelf.notify(HostEvent::FilesChanged);
            (StatusCode::CREATED, Json(entry)).into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// RFC 6266 / 5987 `filename*` value.
fn encode_filename(name: &str) -> String {
    let mut out = String::from("UTF-8''");
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Deserialize)]
struct DownloadQuery {
    #[serde(default)]
    inline: bool,
}

async fn download(
    State(hl): State<HostLink>,
    Path(name): Path<String>,
    Query(q): Query<DownloadQuery>,
) -> Response {
    let path = match hl.store.path_of(&name).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) => return transfer::TransferError::Io(e).into_response(),
    };
    let len = file.metadata().await.map(|m| m.len()).ok();
    let inline = q.inline.then(|| transfer::inline_type(&name)).flatten();
    let disposition = format!(
        "{}; filename*={}",
        if inline.is_some() {
            "inline"
        } else {
            "attachment"
        },
        encode_filename(&name)
    );
    let mut res = Body::from_stream(tokio_util::io::ReaderStream::new(file)).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(inline.unwrap_or("application/octet-stream")),
    );
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    if let Some(len) = len {
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    }
    res
}

async fn delete_file(State(hl): State<HostLink>, Path(name): Path<String>) -> Response {
    match hl.store.delete(&name).await {
        Ok(()) => {
            hl.shelf.notify(HostEvent::FilesChanged);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => e.into_response(),
    }
}

async fn list_clips(State(hl): State<HostLink>) -> Response {
    Json(json!({ "clips": hl.shelf.clips() })).into_response()
}

#[derive(Deserialize)]
struct NewClip {
    text: String,
}

async fn add_clip(State(hl): State<HostLink>, Json(c): Json<NewClip>) -> Response {
    match hl.shelf.add_clip(c.text) {
        Ok(clip) => (StatusCode::CREATED, Json(clip)).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn remove_clip(State(hl): State<HostLink>, Path(id): Path<u64>) -> Response {
    if hl.shelf.remove_clip(id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        err(StatusCode::NOT_FOUND, "That snippet is already gone.")
    }
}

async fn clear_clips(State(hl): State<HostLink>) -> Response {
    hl.shelf.clear_clips();
    StatusCode::NO_CONTENT.into_response()
}

async fn list_links(State(hl): State<HostLink>) -> Response {
    Json(json!({ "links": hl.shelf.pending_links() })).into_response()
}

#[derive(Deserialize)]
struct NewLink {
    url: String,
    #[serde(default)]
    from: String,
}

async fn add_link(State(hl): State<HostLink>, Json(l): Json<NewLink>) -> Response {
    match hl.shelf.open_link(&l.url, &l.from) {
        Ok(req) => (StatusCode::CREATED, Json(req)).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn finish_link(State(hl): State<HostLink>, Path(id): Path<u64>) -> Response {
    hl.shelf.finish_link(id);
    StatusCode::NO_CONTENT.into_response()
}

async fn ls_status(State(hl): State<HostLink>) -> Response {
    Json(hl.localsend.status()).into_response()
}

#[derive(Deserialize)]
struct LsSettings {
    enabled: bool,
    #[serde(default)]
    pin: Option<String>,
}

async fn ls_configure(State(hl): State<HostLink>, Json(s): Json<LsSettings>) -> Response {
    let pin = s
        .pin
        .filter(|p| !p.trim().is_empty())
        .map(|p| p.trim().to_string());
    match hl.localsend.configure(s.enabled, pin) {
        Ok(()) => Json(hl.localsend.status()).into_response(),
        Err(msg) => err(StatusCode::BAD_REQUEST, msg),
    }
}

#[derive(Deserialize)]
struct Decision {
    accept: bool,
}

async fn ls_decide(
    State(hl): State<HostLink>,
    Path(id): Path<u64>,
    Json(d): Json<Decision>,
) -> Response {
    if hl.localsend.decide(id, d.accept) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        err(
            StatusCode::NOT_FOUND,
            "That transfer is no longer waiting. The sender may have given up.",
        )
    }
}

/// Server-sent events: links to open and "something changed" pings, so open pages update
/// without polling.
async fn events(State(hl): State<HostLink>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = tokio_stream::wrappers::BroadcastStream::new(hl.shelf.subscribe()).filter_map(
        |msg| async move {
            // A lagged receiver just skips; the page reloads lists on the next ping anyway.
            let ev = msg.ok()?;
            Some(Ok(Event::default().json_data(ev).ok()?))
        },
    );
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn app(dir: &std::path::Path) -> Router {
        let src = link::write_fixture(&dir.join("fx"), "configured", true).unwrap();
        HostLink::new(TransferStore::new(dir.join("t"), 1_000, 10_000), src).router()
    }

    async fn call(
        app: Router,
        method: &str,
        uri: &str,
        body: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        let (parts, body) = res.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (
            parts.status,
            parts.headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    #[tokio::test]
    async fn file_round_trip_over_http() {
        let tmp = tempfile::tempdir().unwrap();
        let a = app(tmp.path());
        let (s, _, body) = call(
            a.clone(),
            "PUT",
            "/api/host/files/hello%20world.txt",
            "hi there",
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let (s, _, body) = call(a.clone(), "GET", "/api/host/files", "").await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("\"hello world.txt\""), "{body}");

        let (s, h, body) = call(a.clone(), "GET", "/api/host/files/hello%20world.txt", "").await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "hi there"));
        assert_eq!(h["content-type"], "application/octet-stream");
        assert_eq!(
            h["content-disposition"],
            "attachment; filename*=UTF-8''hello%20world.txt"
        );

        let (_, h, _) = call(
            a.clone(),
            "GET",
            "/api/host/files/hello%20world.txt?inline=true",
            "",
        )
        .await;
        assert_eq!(h["content-type"], "text/plain; charset=utf-8");
        assert!(h["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("inline;"));

        let (s, _, _) = call(a.clone(), "DELETE", "/api/host/files/hello%20world.txt", "").await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _, _) = call(a, "GET", "/api/host/files/hello%20world.txt", "").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn html_never_renders_inline_and_traversal_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let a = app(tmp.path());
        call(
            a.clone(),
            "PUT",
            "/api/host/files/x.html",
            "<script>alert(1)</script>",
        )
        .await;
        let (_, h, _) = call(a.clone(), "GET", "/api/host/files/x.html?inline=true", "").await;
        assert_eq!(h["content-type"], "application/octet-stream");
        assert!(h["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment;"));
        let (s, _, _) = call(a.clone(), "PUT", "/api/host/files/..%2Fescape", "x").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, _) = call(a, "PUT", "/api/host/files/big.bin", &"x".repeat(1_001)).await;
        assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(!tmp.path().join("escape").exists());
    }

    #[tokio::test]
    async fn clips_links_and_status() {
        let tmp = tempfile::tempdir().unwrap();
        let a = app(tmp.path());
        let (s, _, _) = call(a.clone(), "POST", "/api/host/clips", r#"{"text":"copied"}"#).await;
        assert_eq!(s, StatusCode::CREATED);
        let (_, _, body) = call(a.clone(), "GET", "/api/host/clips", "").await;
        assert!(body.contains("copied"));

        let (s, _, _) = call(
            a.clone(),
            "POST",
            "/api/host/links",
            r#"{"url":"javascript:alert(1)"}"#,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, body) = call(
            a.clone(),
            "POST",
            "/api/host/links",
            r#"{"url":"https://example.com/","from":"Notes"}"#,
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let (_, _, body) = call(a.clone(), "GET", "/api/host/links", "").await;
        assert!(body.contains("example.com"));

        let (_, _, body) = call(a.clone(), "GET", "/api/host/status", "").await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["link"]["state"], "connected");

        let (s, h, _) = call(a, "GET", "/host/", "").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h["content-type"], "text/html; charset=utf-8");
    }

    #[tokio::test]
    async fn unplug_clears_and_announces() {
        let tmp = tempfile::tempdir().unwrap();
        let fx = tmp.path().join("fx");
        let src = link::write_fixture(&fx, "configured", true).unwrap();
        let hl = HostLink::new(TransferStore::new(tmp.path().join("t"), 1_000, 10_000), src);
        hl.shelf.add_clip("secret".into()).unwrap();
        hl.shelf.open_link("https://example.com/", "Test").unwrap();
        hl.localsend.configure(true, None).unwrap();
        let mut rx = hl.shelf.subscribe();
        tokio::spawn(
            hl.clone()
                .watch_unplug(Duration::from_millis(10), Duration::from_millis(50)),
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(
            !hl.shelf.clips().is_empty(),
            "nothing happens while connected"
        );

        link::write_fixture(&fx, "not attached", false).unwrap();
        let got = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(HostEvent::Unplugged) = rx.recv().await {
                    break;
                }
            }
        })
        .await;
        assert!(got.is_ok(), "no unplug event");
        assert!(hl.shelf.clips().is_empty());
        assert!(hl.shelf.pending_links().is_empty());
        assert!(!hl.localsend.status().enabled);
    }

    #[tokio::test]
    async fn short_blips_are_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let fx = tmp.path().join("fx");
        let src = link::write_fixture(&fx, "configured", true).unwrap();
        let hl = HostLink::new(TransferStore::new(tmp.path().join("t"), 1_000, 10_000), src);
        hl.shelf.add_clip("keep".into()).unwrap();
        tokio::spawn(
            hl.clone()
                .watch_unplug(Duration::from_millis(10), Duration::from_millis(300)),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        link::write_fixture(&fx, "suspended", false).unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        link::write_fixture(&fx, "configured", true).unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(hl.shelf.clips().len(), 1);
    }
}
