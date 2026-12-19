//! LocalSend-compatible receiver, for hosts that have the LocalSend app.
//!
//! This is the optional "companion app" way in: the browser page needs nothing installed,
//! but a host that already runs LocalSend (or can run its portable build) gets the familiar
//! "send to nearby device" flow, with Sidecar showing up as a device.
//!
//! Protocol: LocalSend v2 (<https://github.com/localsend/protocol>), plain HTTP mode.
//! - Discovery: UDP multicast 224.0.0.167:53317. Sidecar announces itself and answers other
//!   devices' announcements over UDP (the protocol's fallback reply), so it needs no HTTP
//!   client and never connects to the host by itself.
//! - Transfer: `prepare-upload` → (the Sidecar user approves on the /host/ page) → `upload`.
//!   Text messages go to the clipboard shelf instead of the transfer area.
//!
//! Safety:
//! - Off by default. Turning it on needs a signed-in user on the /host/ page.
//! - Every socket is bound to the USB interface (SO_BINDTODEVICE), so nobody on café Wi-Fi or
//!   the tailnet can see or reach it. Only the plugged-in computer can.
//! - Every transfer waits for approval on the page; an optional PIN can be required too.
//! - Files land in the same transfer area as browser uploads, with the same name checks.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{oneshot, watch};

use crate::shelf::{HostEvent, Shelf};
use crate::transfer::TransferStore;

pub const MULTICAST_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
pub const DEFAULT_PORT: u16 = 53317;
const PROTOCOL_VERSION: &str = "2.1";
/// How long a sender waits for the Sidecar user to accept.
const DECISION_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_FILES_PER_OFFER: usize = 500;
const MAX_TEXT_PREVIEW: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct LocalSendConfig {
    pub alias: String,
    pub port: u16,
    /// Network interface every socket is bound to.
    pub interface: String,
}

impl Default for LocalSendConfig {
    fn default() -> Self {
        LocalSendConfig {
            alias: "Sidecar".into(),
            port: DEFAULT_PORT,
            interface: "usb0".into(),
        }
    }
}

/// What a LocalSend device says about itself (announce, register and info all use this).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub alias: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub device_model: Option<String>,
    #[serde(default)]
    pub device_type: Option<String>,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub download: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announce: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferedFile {
    pub id: String,
    pub file_name: String,
    pub size: u64,
    #[serde(default)]
    pub file_type: String,
    #[serde(default)]
    pub preview: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PrepareUpload {
    pub info: DeviceInfo,
    pub files: HashMap<String, OfferedFile>,
}

/// A transfer waiting for the Sidecar user, as the page shows it.
#[derive(Debug, Clone, Serialize)]
pub struct OfferView {
    pub id: u64,
    pub from: String,
    pub device: Option<String>,
    pub files: Vec<OfferFileView>,
    pub total_bytes: u64,
    /// True when it is a text message (goes to the clipboard shelf).
    pub text: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfferFileView {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalSendStatus {
    pub enabled: bool,
    pub listening: bool,
    pub pin_required: bool,
    pub alias: String,
    pub port: u16,
    pub interface: String,
    pub offers: Vec<OfferView>,
    pub receiving: bool,
    pub last_error: Option<String>,
}

struct Session {
    id: String,
    /// fileId -> (token, saved-as name, declared size, done)
    files: HashMap<String, SessionFile>,
}

struct SessionFile {
    token: String,
    name: String,
    size: u64,
    done: bool,
}

struct Inner {
    pin: Option<String>,
    next_offer: u64,
    offers: Vec<(OfferView, Option<oneshot::Sender<bool>>)>,
    session: Option<Session>,
    listening: bool,
    last_error: Option<String>,
}

#[derive(Clone)]
pub struct LocalSend {
    cfg: Arc<LocalSendConfig>,
    fingerprint: Arc<String>,
    enabled: watch::Sender<bool>,
    inner: Arc<Mutex<Inner>>,
    store: Arc<TransferStore>,
    shelf: Arc<Shelf>,
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if getrandom::fill(&mut buf).is_err() {
        // Only used for session tokens; refuse to hand out predictable ones.
        panic!("no secure randomness available");
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// LocalSend names can carry folders (`photos/a.jpg`); the transfer area is flat.
fn flatten_name(name: &str) -> String {
    let flat: String = name
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .collect::<Vec<_>>()
        .join(" - ");
    flat.trim_start_matches('.').trim_end().to_string()
}

fn is_text_message(files: &HashMap<String, OfferedFile>) -> bool {
    !files.is_empty()
        && files.values().all(|f| {
            f.file_type.starts_with("text/")
                && f.preview
                    .as_ref()
                    .is_some_and(|p| !p.is_empty() && p.len() <= MAX_TEXT_PREVIEW)
        })
}

impl LocalSend {
    pub fn new(cfg: LocalSendConfig, store: Arc<TransferStore>, shelf: Arc<Shelf>) -> Self {
        LocalSend {
            cfg: Arc::new(cfg),
            fingerprint: Arc::new(random_hex(32)),
            enabled: watch::channel(false).0,
            inner: Arc::new(Mutex::new(Inner {
                pin: None,
                next_offer: 1,
                offers: Vec::new(),
                session: None,
                listening: false,
                last_error: None,
            })),
            store,
            shelf,
        }
    }

    pub fn info(&self, announce: Option<bool>) -> DeviceInfo {
        DeviceInfo {
            alias: self.cfg.alias.clone(),
            version: PROTOCOL_VERSION.into(),
            device_model: Some("Sidecar".into()),
            device_type: Some("headless".into()),
            fingerprint: self.fingerprint.to_string(),
            port: Some(self.cfg.port),
            protocol: Some("http".into()),
            download: Some(false),
            announce,
        }
    }

    pub fn status(&self) -> LocalSendStatus {
        let g = self.inner.lock().unwrap();
        LocalSendStatus {
            enabled: *self.enabled.borrow(),
            listening: g.listening,
            pin_required: g.pin.is_some(),
            alias: self.cfg.alias.clone(),
            port: self.cfg.port,
            interface: self.cfg.interface.clone(),
            offers: g.offers.iter().map(|(v, _)| v.clone()).collect(),
            receiving: g.session.is_some(),
            last_error: g.last_error.clone(),
        }
    }

    fn changed(&self) {
        self.shelf.notify(HostEvent::LocalSendChanged);
    }

    /// Turn the receiver on or off, and set or clear the PIN (6 to 12 digits).
    pub fn configure(&self, enabled: bool, pin: Option<String>) -> Result<(), &'static str> {
        if let Some(p) = &pin {
            if !(6..=12).contains(&p.len()) || !p.chars().all(|c| c.is_ascii_digit()) {
                return Err("The PIN must be 6 to 12 digits.");
            }
        }
        {
            let mut g = self.inner.lock().unwrap();
            g.pin = pin;
            if !enabled {
                g.session = None;
                for (_, tx) in g.offers.drain(..) {
                    if let Some(tx) = tx {
                        let _ = tx.send(false);
                    }
                }
            }
        }
        self.enabled.send_replace(enabled);
        self.changed();
        Ok(())
    }

    /// The Sidecar user accepted or declined an offer. False when it is no longer waiting.
    pub fn decide(&self, offer: u64, accept: bool) -> bool {
        let tx = {
            let mut g = self.inner.lock().unwrap();
            let Some(pos) = g.offers.iter().position(|(v, _)| v.id == offer) else {
                return false;
            };
            g.offers.remove(pos).1
        };
        self.changed();
        tx.is_some_and(|tx| tx.send(accept).is_ok())
    }

    /// Handle `prepare-upload`. Waits for the user's decision.
    pub async fn prepare(&self, req: PrepareUpload, pin: Option<&str>) -> Response {
        if !*self.enabled.borrow() {
            return StatusCode::FORBIDDEN.into_response();
        }
        if req.files.is_empty() || req.files.len() > MAX_FILES_PER_OFFER {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let text = is_text_message(&req.files);
        let (rx, offer_id) = {
            let mut g = self.inner.lock().unwrap();
            if let Some(want) = &g.pin {
                if pin != Some(want.as_str()) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
            }
            if g.session.is_some() || !g.offers.is_empty() {
                return StatusCode::CONFLICT.into_response();
            }
            let mut files: Vec<OfferFileView> = req
                .files
                .values()
                .map(|f| OfferFileView {
                    name: if text {
                        f.preview.clone().unwrap_or_default()
                    } else {
                        flatten_name(&f.file_name)
                    },
                    size: f.size,
                })
                .collect();
            files.sort_by(|a, b| a.name.cmp(&b.name));
            let (tx, rx) = oneshot::channel();
            let id = g.next_offer;
            g.next_offer += 1;
            let alias: String = req
                .info
                .alias
                .chars()
                .filter(|c| !c.is_control())
                .take(60)
                .collect();
            g.offers.push((
                OfferView {
                    id,
                    from: if alias.is_empty() {
                        "A device".into()
                    } else {
                        alias
                    },
                    device: req
                        .info
                        .device_model
                        .clone()
                        .map(|m| m.chars().take(60).collect()),
                    total_bytes: req.files.values().map(|f| f.size).sum(),
                    files,
                    text,
                },
                Some(tx),
            ));
            (rx, id)
        };
        self.changed();

        let accepted = matches!(
            tokio::time::timeout(DECISION_TIMEOUT, rx).await,
            Ok(Ok(true))
        );
        {
            // Timed out: drop the offer so the page stops showing it.
            let mut g = self.inner.lock().unwrap();
            g.offers.retain(|(v, _)| v.id != offer_id);
        }
        self.changed();
        if !accepted {
            return StatusCode::FORBIDDEN.into_response();
        }

        if text {
            for f in req.files.values() {
                if let Some(p) = &f.preview {
                    let _ = self.shelf.add_clip(p.clone());
                }
            }
            return StatusCode::NO_CONTENT.into_response();
        }

        let session = Session {
            id: random_hex(16),
            files: req
                .files
                .values()
                .map(|f| {
                    (
                        f.id.clone(),
                        SessionFile {
                            token: random_hex(16),
                            name: flatten_name(&f.file_name),
                            size: f.size,
                            done: false,
                        },
                    )
                })
                .collect(),
        };
        let body = json!({
            "sessionId": session.id,
            "files": session.files.iter().map(|(k, v)| (k.clone(), v.token.clone())).collect::<HashMap<_, _>>(),
        });
        self.inner.lock().unwrap().session = Some(session);
        self.changed();
        Json(body).into_response()
    }

    /// Handle `upload`: stream one file of the accepted session into the transfer area.
    pub async fn upload(&self, q: UploadQuery, req: Request) -> Response {
        let (name, size) = {
            let g = self.inner.lock().unwrap();
            let Some(s) = g.session.as_ref().filter(|s| s.id == q.session_id) else {
                return StatusCode::FORBIDDEN.into_response();
            };
            match s.files.get(&q.file_id) {
                Some(f) if f.token == q.token && !f.done => (f.name.clone(), f.size),
                _ => return StatusCode::FORBIDDEN.into_response(),
            }
        };
        let body = req.into_body().into_data_stream();
        let result = self.store.put(&name, Some(size), body).await;
        let mut g = self.inner.lock().unwrap();
        let finished = match g.session.as_mut().filter(|s| s.id == q.session_id) {
            Some(s) => {
                if result.is_ok() {
                    if let Some(f) = s.files.get_mut(&q.file_id) {
                        f.done = true;
                    }
                }
                s.files.values().all(|f| f.done)
            }
            None => false,
        };
        if finished {
            g.session = None;
        }
        drop(g);
        self.shelf.notify(HostEvent::FilesChanged);
        if finished {
            self.changed();
        }
        match result {
            Ok(_) => StatusCode::OK.into_response(),
            Err(crate::transfer::TransferError::TooLarge { .. }) => {
                StatusCode::INSUFFICIENT_STORAGE.into_response()
            }
            Err(crate::transfer::TransferError::BadName(_)) => {
                StatusCode::BAD_REQUEST.into_response()
            }
            Err(e) => {
                tracing::warn!("localsend upload: {e}");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }

    pub fn cancel(&self, session_id: &str) {
        let mut g = self.inner.lock().unwrap();
        if g.session.as_ref().is_some_and(|s| s.id == session_id) {
            g.session = None;
            drop(g);
            self.changed();
        }
    }

    /// The LocalSend-facing HTTP routes (served only on the USB interface).
    pub fn protocol_router(&self) -> Router {
        Router::new()
            .route("/api/localsend/v2/info", get(ls_info))
            .route("/api/localsend/v2/register", post(ls_register))
            .route("/api/localsend/v2/prepare-upload", post(ls_prepare))
            .route("/api/localsend/v2/upload", post(ls_upload))
            .route("/api/localsend/v2/cancel", post(ls_cancel))
            .with_state(self.clone())
    }

    /// Run forever: whenever the receiver is switched on, bind to the USB interface, serve and
    /// announce; when switched off, close everything.
    pub async fn supervise(self) {
        let mut rx = self.enabled.subscribe();
        loop {
            while !*rx.borrow_and_update() {
                if rx.changed().await.is_err() {
                    return;
                }
            }
            let run = self.clone().run();
            tokio::select! {
                res = run => {
                    let msg = match res {
                        Ok(()) => None,
                        Err(e) => {
                            tracing::warn!("localsend: {e}");
                            Some(format!("LocalSend couldn't start on {}: {e}", self.cfg.interface))
                        }
                    };
                    self.set_listening(false, msg);
                    // Retry after a pause (the USB interface may not exist yet).
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                        _ = rx.changed() => {}
                    }
                }
                _ = async { while rx.changed().await.is_ok() { if !*rx.borrow() { break; } } } => {
                    self.set_listening(false, None);
                }
            }
        }
    }

    fn set_listening(&self, on: bool, err: Option<String>) {
        {
            let mut g = self.inner.lock().unwrap();
            g.listening = on;
            g.last_error = err;
        }
        self.changed();
    }

    async fn run(self) -> std::io::Result<()> {
        let tcp = bound_tcp(&self.cfg.interface, self.cfg.port)?;
        let udp = bound_udp(&self.cfg.interface, self.cfg.port)?;
        self.set_listening(true, None);
        tracing::info!(iface = %self.cfg.interface, port = self.cfg.port, "localsend receiver on");
        let server = axum::serve(tcp, self.protocol_router());
        tokio::select! {
            r = server => r,
            r = self.discovery(udp) => r,
        }
    }

    async fn discovery(&self, udp: tokio::net::UdpSocket) -> std::io::Result<()> {
        let group = SocketAddr::V4(SocketAddrV4::new(MULTICAST_GROUP, self.cfg.port));
        let announce = serde_json::to_vec(&self.info(Some(true))).expect("info serializes");
        let reply = serde_json::to_vec(&self.info(Some(false))).expect("info serializes");
        for _ in 0..3 {
            udp.send_to(&announce, group).await?;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        let mut buf = vec![0u8; 4096];
        loop {
            tokio::select! {
                _ = tick.tick() => { udp.send_to(&announce, group).await?; }
                r = udp.recv_from(&mut buf) => {
                    let (n, _from) = r?;
                    let Ok(peer) = serde_json::from_slice::<DeviceInfo>(&buf[..n]) else { continue };
                    if peer.fingerprint != *self.fingerprint && peer.announce == Some(true) {
                        udp.send_to(&reply, group).await?;
                    }
                }
            }
        }
    }
}

fn bound_tcp(iface: &str, port: u16) -> std::io::Result<tokio::net::TcpListener> {
    use socket2::{Domain, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    s.set_reuse_address(true)?;
    s.bind_device(Some(iface.as_bytes()))?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    s.listen(16)?;
    s.set_nonblocking(true)?;
    tokio::net::TcpListener::from_std(s.into())
}

fn bound_udp(iface: &str, port: u16) -> std::io::Result<tokio::net::UdpSocket> {
    use socket2::{Domain, InterfaceIndexOrAddress, Protocol, Socket, Type};
    let index = nix::net::if_::if_nametoindex(iface).map_err(std::io::Error::from)?;
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    s.bind_device(Some(iface.as_bytes()))?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    s.join_multicast_v4_n(&MULTICAST_GROUP, &InterfaceIndexOrAddress::Index(index))?;
    if let Some(addr) = crate::link::ipv4_of(iface)
        .first()
        .and_then(|a| a.parse::<Ipv4Addr>().ok())
    {
        s.set_multicast_if_v4(&addr)?;
    }
    s.set_multicast_loop_v4(false)?;
    s.set_nonblocking(true)?;
    tokio::net::UdpSocket::from_std(s.into())
}

#[derive(Deserialize)]
struct PinQuery {
    pin: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadQuery {
    pub session_id: String,
    pub file_id: String,
    pub token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelQuery {
    session_id: String,
}

async fn ls_info(State(ls): State<LocalSend>) -> Json<DeviceInfo> {
    Json(ls.info(None))
}

async fn ls_register(State(ls): State<LocalSend>) -> Json<DeviceInfo> {
    Json(ls.info(None))
}

async fn ls_prepare(
    State(ls): State<LocalSend>,
    Query(q): Query<PinQuery>,
    Json(req): Json<PrepareUpload>,
) -> Response {
    ls.prepare(req, q.pin.as_deref()).await
}

async fn ls_upload(
    State(ls): State<LocalSend>,
    Query(q): Query<UploadQuery>,
    req: Request,
) -> Response {
    ls.upload(q, req).await
}

async fn ls_cancel(State(ls): State<LocalSend>, Query(q): Query<CancelQuery>) -> StatusCode {
    ls.cancel(&q.session_id);
    StatusCode::OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn setup(dir: &std::path::Path) -> LocalSend {
        LocalSend::new(
            LocalSendConfig::default(),
            Arc::new(TransferStore::new(dir, 1_000_000, 10_000_000)),
            Arc::new(Shelf::new()),
        )
    }

    async fn post(app: &Router, uri: &str, body: Body) -> (StatusCode, String) {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(body)
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let b = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&b).into_owned())
    }

    fn offer(files: &str) -> Body {
        Body::from(format!(
            r#"{{"info":{{"alias":"Host PC","version":"2.1","deviceModel":"Windows","deviceType":"desktop","fingerprint":"abc","port":53317,"protocol":"https","download":false}},"files":{files}}}"#
        ))
    }

    /// Accept the first offer that appears.
    fn auto_decide(ls: &LocalSend, accept: bool) {
        let ls = ls.clone();
        tokio::spawn(async move {
            for _ in 0..200 {
                if let Some(o) = ls.status().offers.first() {
                    ls.decide(o.id, accept);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
    }

    #[tokio::test]
    async fn refuses_when_off_and_info_describes_sidecar() {
        let tmp = tempfile::tempdir().unwrap();
        let ls = setup(tmp.path());
        let app = ls.protocol_router();
        let (s, _) = post(
            &app,
            "/api/localsend/v2/prepare-upload",
            offer(r#"{"f1":{"id":"f1","fileName":"a.txt","size":1,"fileType":"text/plain"}}"#),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, body) = post(&app, "/api/localsend/v2/register", Body::from("{}")).await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (v["alias"].as_str(), v["protocol"].as_str()),
            (Some("Sidecar"), Some("http"))
        );
    }

    #[tokio::test]
    async fn accepted_files_land_in_the_transfer_area() {
        let tmp = tempfile::tempdir().unwrap();
        let ls = setup(tmp.path());
        ls.configure(true, None).unwrap();
        let app = ls.protocol_router();
        auto_decide(&ls, true);
        let (s, body) = post(
            &app,
            "/api/localsend/v2/prepare-upload",
            offer(r#"{"f1":{"id":"f1","fileName":"photos/../trip.jpg","size":5,"fileType":"image/jpeg"}}"#),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let sid = v["sessionId"].as_str().unwrap();
        let token = v["files"]["f1"].as_str().unwrap();

        let (s, _) = post(
            &app,
            &format!("/api/localsend/v2/upload?sessionId={sid}&fileId=f1&token=wrong"),
            Body::from("hello"),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = post(
            &app,
            &format!("/api/localsend/v2/upload?sessionId={sid}&fileId=f1&token={token}"),
            Body::from("hello"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("photos - trip.jpg")).unwrap(),
            "hello"
        );
        assert!(
            !ls.status().receiving,
            "session ends when all files arrived"
        );
        // The token can't be reused.
        let (s, _) = post(
            &app,
            &format!("/api/localsend/v2/upload?sessionId={sid}&fileId=f1&token={token}"),
            Body::from("again"),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn declined_offers_and_wrong_pins_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let ls = setup(tmp.path());
        ls.configure(true, Some("123456".into())).unwrap();
        let app = ls.protocol_router();
        let files = r#"{"f1":{"id":"f1","fileName":"a.bin","size":1,"fileType":"application/octet-stream"}}"#;
        let (s, _) = post(
            &app,
            "/api/localsend/v2/prepare-upload?pin=000000",
            offer(files),
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        auto_decide(&ls, false);
        let (s, _) = post(
            &app,
            "/api/localsend/v2/prepare-upload?pin=123456",
            offer(files),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(ls.status().offers.is_empty());
        assert!(ls.configure(true, Some("12ab".into())).is_err());
    }

    #[tokio::test]
    async fn text_messages_go_to_the_clipboard_shelf() {
        let tmp = tempfile::tempdir().unwrap();
        let ls = setup(tmp.path());
        ls.configure(true, None).unwrap();
        let app = ls.protocol_router();
        auto_decide(&ls, true);
        let (s, _) = post(
            &app,
            "/api/localsend/v2/prepare-upload",
            offer(r#"{"t":{"id":"t","fileName":"t.txt","size":11,"fileType":"text/plain","preview":"hello there"}}"#),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(ls.shelf.clips()[0].text, "hello there");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn turning_off_declines_waiting_offers() {
        let tmp = tempfile::tempdir().unwrap();
        let ls = setup(tmp.path());
        ls.configure(true, None).unwrap();
        let app = ls.protocol_router();
        let ls2 = ls.clone();
        tokio::spawn(async move {
            while ls2.status().offers.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            ls2.configure(false, None).unwrap();
        });
        let (s, _) = post(
            &app,
            "/api/localsend/v2/prepare-upload",
            offer(r#"{"f":{"id":"f","fileName":"x","size":1}}"#),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }

    #[test]
    fn names_are_flattened() {
        assert_eq!(flatten_name("a/b\\c.txt"), "a - b - c.txt");
        assert_eq!(flatten_name("../../etc/passwd"), "etc - passwd");
        assert_eq!(flatten_name(".hidden"), "hidden");
    }
}
