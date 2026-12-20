//! `sidecar-portal`: the captive portal sign-in proxy.
//!
//! It runs only while the helper has a sign-in session open (`sidecar-portal.path` starts it
//! when the session file appears; it exits when the helper removes the file). It listens
//! on port 8098, which the firewall opens on the USB link only, and fetches every page from
//! the network behind the portal: sockets are bound to that interface, names are resolved
//! through that network's DNS server, and destinations on the Pi itself or the USB link are
//! refused. Links, redirects and cookies are rewritten (see `sidecar_net::portal`) so the
//! host's browser stays on the proxy.
//!
//! It runs as its own unprivileged user and never sees the dashboard's sign-in cookie: it is
//! a different origin (another port), and it serves no scripts of its own.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use sidecar_net::portal::{self, PortalSession, Site};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::rustls;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const FETCH_TIMEOUT: Duration = Duration::from_secs(25);
const DNS_TIMEOUT: Duration = Duration::from_secs(3);

/// Request headers passed on to the portal (besides the rewritten ones).
const FORWARD_HEADERS: &[HeaderName] = &[
    header::ACCEPT,
    header::ACCEPT_LANGUAGE,
    header::CONTENT_TYPE,
    header::USER_AGENT,
    header::CACHE_CONTROL,
    header::PRAGMA,
    header::AUTHORIZATION,
];

/// Response headers never passed back: hop-by-hop, ones that would break the rewritten
/// page, and the two that are rewritten.
const DROP_RESPONSE_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "transfer-encoding",
    "content-length",
    "te",
    "trailer",
    "upgrade",
    "proxy-authenticate",
    "proxy-connection",
    "strict-transport-security",
    "content-security-policy",
    "content-security-policy-report-only",
    "x-frame-options",
    "alt-svc",
    "report-to",
    "reporting-endpoints",
    "nel",
    "public-key-pins",
    "clear-site-data",
    "referrer-policy",
    "cache-control",
    "set-cookie",
    "location",
];

pub struct Proxy {
    session: RwLock<PortalSession>,
    /// Development: allow loopback destinations and don't bind to the interface.
    dev: bool,
    probe_url: String,
    tls: tokio_rustls::TlsConnector,
}

#[derive(Debug)]
enum FetchError {
    /// Shown to the user as is.
    User(String),
    Certificate(String),
}

impl From<anyhow::Error> for FetchError {
    fn from(e: anyhow::Error) -> Self {
        FetchError::User(format!("{e:#}"))
    }
}

struct Fetched {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Proxy {
    pub fn new(session: PortalSession, dev: bool, probe_url: Option<String>) -> Arc<Self> {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        // ring rather than aws-lc-rs: it builds on the Pi without cmake. Post-quantum key
        // exchange (what the deprecation is about) doesn't matter for a sign-in page.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(Proxy {
            session: RwLock::new(session),
            dev,
            probe_url: probe_url.unwrap_or_else(|| portal::PROBE_URL.into()),
            tls: tokio_rustls::TlsConnector::from(Arc::new(config)),
        })
    }

    fn session(&self) -> PortalSession {
        self.session.read().unwrap().clone()
    }

    pub fn set_session(&self, s: PortalSession) {
        *self.session.write().unwrap() = s;
    }

    fn allowed(&self, ip: IpAddr) -> bool {
        if self.dev && ip.is_loopback() {
            return true;
        }
        self.session().destination_allowed(ip)
    }

    async fn resolve(&self, host: &str) -> Result<Vec<Ipv4Addr>, FetchError> {
        if let Ok(ip) = host.parse::<Ipv4Addr>() {
            return Ok(vec![ip]);
        }
        let s = self.session();
        if s.dns.is_empty() || self.dev {
            // No DNS server from the network, or development: the system resolver.
            let addrs: Vec<Ipv4Addr> = tokio::net::lookup_host((host, 0))
                .await
                .map_err(|e| FetchError::User(format!("could not look up {host}: {e}")))?
                .filter_map(|a| match a.ip() {
                    IpAddr::V4(v4) => Some(v4),
                    IpAddr::V6(_) => None,
                })
                .collect();
            if addrs.is_empty() {
                return Err(FetchError::User(format!("no IPv4 address for {host}")));
            }
            return Ok(addrs);
        }
        let mut last = String::from("no DNS server answered");
        for server in &s.dns {
            match self.dns_ask(*server, host).await {
                Ok(a) => return Ok(a),
                Err(e) => last = format!("{e:#}"),
            }
        }
        Err(FetchError::User(format!(
            "could not look up {host}: {last}"
        )))
    }

    async fn dns_ask(&self, server: Ipv4Addr, host: &str) -> Result<Vec<Ipv4Addr>> {
        let mut idb = [0u8; 2];
        getrandom::fill(&mut idb).map_err(|e| anyhow!("no randomness: {e}"))?;
        let id = u16::from_be_bytes(idb);
        let query = portal::dns_query(id, host).context("not a valid host name")?;
        let sock = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )?;
        sock.set_nonblocking(true)?;
        self.bind_device(&sock)?;
        sock.bind(&SocketAddr::from(([0, 0, 0, 0], 0)).into())?;
        let udp = tokio::net::UdpSocket::from_std(sock.into())?;
        udp.connect((server, 53)).await?;
        udp.send(&query).await?;
        let mut buf = [0u8; 1500];
        let n = tokio::time::timeout(DNS_TIMEOUT, udp.recv(&mut buf))
            .await
            .map_err(|_| anyhow!("{server} did not answer"))??;
        portal::dns_parse_a(&buf[..n], id).map_err(|e| anyhow!(e))
    }

    fn bind_device(&self, sock: &socket2::Socket) -> Result<()> {
        if self.dev {
            return Ok(());
        }
        let iface = self.session().interface;
        sock.bind_device(Some(iface.as_bytes()))
            .with_context(|| format!("could not use {iface}"))
    }

    async fn connect(&self, site: &Site) -> Result<tokio::net::TcpStream, FetchError> {
        let addrs = self.resolve(&site.host).await?;
        let Some(ip) = addrs.into_iter().find(|a| self.allowed(IpAddr::V4(*a))) else {
            return Err(FetchError::User(format!(
                "{} points at an address the sign-in proxy doesn't go to (the Sidecar itself \
                 or its USB link)",
                site.host
            )));
        };
        let sock = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )
        .map_err(anyhow::Error::from)?;
        sock.set_nonblocking(true).map_err(anyhow::Error::from)?;
        self.bind_device(&sock)?;
        let std: std::net::TcpStream = sock.into();
        let socket = tokio::net::TcpSocket::from_std_stream(std);
        let addr = SocketAddr::from((ip, site.port_or_default()));
        match tokio::time::timeout(CONNECT_TIMEOUT, socket.connect(addr)).await {
            Ok(Ok(s)) => Ok(s),
            Ok(Err(e)) => Err(FetchError::User(format!(
                "could not connect to {}: {e}",
                site.authority()
            ))),
            Err(_) => Err(FetchError::User(format!(
                "{} did not answer",
                site.authority()
            ))),
        }
    }

    async fn fetch(
        &self,
        method: Method,
        site: &Site,
        path: &str,
        headers: HeaderMap,
        body: Bytes,
    ) -> Result<Fetched, FetchError> {
        match tokio::time::timeout(
            FETCH_TIMEOUT,
            self.fetch_inner(method, site, path, headers, body),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => Err(FetchError::User(format!(
                "{} took too long to answer",
                site.authority()
            ))),
        }
    }

    async fn fetch_inner(
        &self,
        method: Method,
        site: &Site,
        path: &str,
        mut headers: HeaderMap,
        body: Bytes,
    ) -> Result<Fetched, FetchError> {
        let tcp = self.connect(site).await?;
        headers.insert(
            header::HOST,
            HeaderValue::from_str(&site.authority()).map_err(anyhow::Error::from)?,
        );
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
        if !body.is_empty() || method == Method::POST || method == Method::PUT {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
        }
        let mut req = hyper::Request::builder()
            .method(method)
            .uri(path)
            .body(Full::new(body))
            .map_err(anyhow::Error::from)?;
        *req.headers_mut() = headers;

        if site.https {
            let name = rustls::pki_types::ServerName::try_from(site.host.clone())
                .map_err(|_| FetchError::User(format!("{} isn't a valid name", site.host)))?;
            let tls = self.tls.connect(name, tcp).await.map_err(|e| {
                if e.to_string().to_ascii_lowercase().contains("certificate") {
                    FetchError::Certificate(site.host.clone())
                } else {
                    FetchError::User(format!("secure connection to {} failed: {e}", site.host))
                }
            })?;
            send(tls, req).await
        } else {
            send(tcp, req).await
        }
    }
}

async fn send<S>(stream: S, req: hyper::Request<Full<Bytes>>) -> Result<Fetched, FetchError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| FetchError::User(format!("the sign-in page didn't answer: {e}")))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let res = sender
        .send_request(req)
        .await
        .map_err(|e| FetchError::User(format!("the sign-in page didn't answer: {e}")))?;
    let (parts, body) = res.into_parts();
    let body = Limited::new(body, portal::MAX_RESPONSE_BYTES)
        .collect()
        .await
        .map_err(|_| FetchError::User("the page is too large or was cut off".into()))?
        .to_bytes();
    Ok(Fetched {
        status: parts.status,
        headers: parts.headers,
        body,
    })
}

pub fn router(proxy: Arc<Proxy>) -> Router {
    Router::new().fallback(handle).with_state(proxy)
}

/// Requests must name the proxy by address (the host reaches it over USB). A name means
/// DNS rebinding: another website trying to read the proxy through the user's browser.
fn host_ok(headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let h = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
    h.parse::<Ipv4Addr>().is_ok()
}

async fn handle(State(p): State<Arc<Proxy>>, req: Request<Body>) -> Response {
    if !host_ok(req.headers()) {
        return page(
            StatusCode::MISDIRECTED_REQUEST,
            "Wrong address",
            "Open the sign-in page from the Sidecar dashboard.",
        );
    }
    if p.session().expired(now_unix()) {
        return page(
            StatusCode::GONE,
            "Sign-in closed",
            "This sign-in has ended. Start it again from the Network page on the Sidecar dashboard.",
        );
    }
    let pq = req
        .uri()
        .path_and_query()
        .map(|x| x.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    if pq == "/" {
        return start(&p).await;
    }
    if let Some((site, path)) = portal::from_proxy_path(&pq) {
        return forward(&p, req, site, path).await;
    }
    // A root-relative request a script made ("/login"): send it to the site it came from.
    // 307 keeps the method and body.
    let referer = req
        .headers()
        .get(header::REFERER)
        .and_then(|v| v.to_str().ok());
    let cookie = req
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(portal::last_site_cookie);
    match portal::site_for_stray(referer, cookie) {
        Some(site) => redirect(
            StatusCode::TEMPORARY_REDIRECT,
            &format!("{}{pq}", site.prefix()),
        ),
        None => page(
            StatusCode::NOT_FOUND,
            "Not found",
            "Open the sign-in page from the Sidecar dashboard.",
        ),
    }
}

/// The start page: ask the probe URL. A portal answers with its sign-in page (or a redirect
/// to it); show that. If the real answer comes back, the network already lets us through.
async fn start(p: &Proxy) -> Response {
    let Some((site, path)) = Site::split_url(&p.probe_url) else {
        return page(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Error",
            "Bad probe address.",
        );
    };
    match p
        .fetch(Method::GET, &site, &path, HeaderMap::new(), Bytes::new())
        .await
    {
        Ok(f) if portal::probe_says_online(f.status.as_u16(), &f.body) => {
            let network = p.session().network.unwrap_or_else(|| "This network".into());
            page(
                StatusCode::OK,
                "You're signed in",
                &format!(
                    "{} is letting the Sidecar through. You can close this tab; the dashboard \
                     notices within a few seconds.",
                    escape(&network)
                ),
            )
        }
        Ok(_) => redirect(StatusCode::FOUND, &format!("{}{path}", site.prefix())),
        Err(e) => fetch_error(e),
    }
}

async fn forward(p: &Proxy, req: Request<Body>, site: Site, path: String) -> Response {
    let (parts, body) = req.into_parts();
    let body = match axum::body::to_bytes(body, portal::MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return page(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Too large",
                "That form is too large to send.",
            )
        }
    };
    let mut headers = HeaderMap::new();
    for name in FORWARD_HEADERS {
        for v in parts.headers.get_all(name) {
            headers.append(name.clone(), v.clone());
        }
    }
    if let Some(c) = parts
        .headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(portal::upstream_cookies)
    {
        if let Ok(v) = HeaderValue::from_str(&c) {
            headers.insert(header::COOKIE, v);
        }
    }
    let referer = parts
        .headers
        .get(header::REFERER)
        .and_then(|v| v.to_str().ok())
        .and_then(portal::upstream_referer);
    if parts.headers.contains_key(header::ORIGIN) {
        // The browser's Origin is the proxy; the portal expects the page's own site.
        let origin = referer
            .as_deref()
            .and_then(Site::split_url)
            .map(|(s, _)| s.origin())
            .unwrap_or_else(|| site.origin());
        if let Ok(v) = HeaderValue::from_str(&origin) {
            headers.insert(header::ORIGIN, v);
        }
    }
    if let Some(v) = referer.and_then(|r| HeaderValue::from_str(&r).ok()) {
        headers.insert(header::REFERER, v);
    }

    let fetched = match p.fetch(parts.method, &site, &path, headers, body).await {
        Ok(f) => f,
        Err(e) => return fetch_error(e),
    };
    respond(&site, fetched)
}

fn respond(site: &Site, f: Fetched) -> Response {
    let mut out = HeaderMap::new();
    for (name, value) in &f.headers {
        if !DROP_RESPONSE_HEADERS.contains(&name.as_str()) {
            out.append(name.clone(), value.clone());
        }
    }
    if let Some(loc) = f
        .headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Ok(v) = HeaderValue::from_str(&portal::rewrite_location(loc, site)) {
            out.insert(header::LOCATION, v);
        }
    }
    for c in f.headers.get_all(header::SET_COOKIE) {
        if let Some(v) = c
            .to_str()
            .ok()
            .and_then(|c| portal::rewrite_set_cookie(c, site))
            .and_then(|c| HeaderValue::from_str(&c).ok())
        {
            out.append(header::SET_COOKIE, v);
        }
    }
    let content_type = f
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let encoded = f
        .headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|e| !e.eq_ignore_ascii_case("identity"));
    let body = if portal::rewritable(&content_type) && !encoded {
        match std::str::from_utf8(&f.body) {
            Ok(text) => Bytes::from(portal::rewrite_body(text, site)),
            Err(_) => f.body,
        }
    } else {
        f.body
    };
    if content_type.to_ascii_lowercase().starts_with("text/html") {
        if let Ok(v) = HeaderValue::from_str(&format!(
            "{}={}; Path=/; HttpOnly; SameSite=Lax",
            portal::LAST_SITE_COOKIE,
            portal::last_site_value(site)
        )) {
            out.append(header::SET_COOKIE, v);
        }
    }
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    let mut res = Response::new(Body::from(body));
    *res.status_mut() = f.status;
    *res.headers_mut() = out;
    res
}

fn fetch_error(e: FetchError) -> Response {
    match e {
        FetchError::User(msg) => {
            tracing::info!("sign-in page fetch failed: {msg}");
            page(
                StatusCode::BAD_GATEWAY,
                "The sign-in page didn't load",
                &format!(
                    "{}. Try again, or go back to the dashboard and use this computer's internet \
                     sharing instead.",
                    escape(&msg)
                ),
            )
        }
        FetchError::Certificate(host) => page(
            StatusCode::BAD_GATEWAY,
            "The sign-in page isn't secure",
            &format!(
                "{} has a certificate that couldn't be checked, so the Sidecar won't send your \
                 details there. Ask the venue for help, or use this computer's internet sharing \
                 instead.",
                escape(&host)
            ),
        ),
    }
}

fn redirect(status: StatusCode, location: &str) -> Response {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = status;
    if let Ok(v) = HeaderValue::from_str(location) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The proxy's own pages: plain HTML, no scripts.
fn page(status: StatusCode, title: &str, body_html: &str) -> Response {
    let html = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{t} · Sidecar</title><style>body{{font:15px/1.5 system-ui,sans-serif;\
         max-width:34rem;margin:15vh auto;padding:0 1.25rem;color:#1d2530;background:#f6f8fa}}\
         h1{{font-size:1.25rem;margin:0 0 .5rem}}p{{margin:0;color:#3a4654}}\
         @media (prefers-color-scheme:dark){{body{{color:#e6ebf1;background:#14191f}}\
         p{{color:#b3bfcc}}}}</style></head><body><h1>{t}</h1><p>{body_html}</p></body></html>",
        t = escape(title)
    );
    let mut res = (status, html).into_response();
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'"),
    );
    res
}

/// Reads the session file; `None` when it's gone or unreadable.
fn read_session(path: &std::path::Path) -> Option<PortalSession> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Reads the session file; `None` when it's gone, unreadable or expired.
pub fn load_session(path: &std::path::Path) -> Option<PortalSession> {
    read_session(path).filter(|s| !s.expired(now_unix()))
}

pub struct Config {
    pub session_path: PathBuf,
    pub listen: SocketAddr,
    pub dev: bool,
    pub probe_url: Option<String>,
}

/// Serves until the session file goes away or expires.
pub async fn run(cfg: Config) -> Result<()> {
    let Some(session) = load_session(&cfg.session_path) else {
        tracing::info!("no open sign-in session; exiting");
        return Ok(());
    };
    tracing::info!(
        interface = %session.interface,
        listen = %cfg.listen,
        "captive portal sign-in proxy started"
    );
    let proxy = Proxy::new(session, cfg.dev, cfg.probe_url.clone());
    let listener = tokio::net::TcpListener::bind(cfg.listen)
        .await
        .with_context(|| format!("could not listen on {}", cfg.listen))?;
    let watch = proxy.clone();
    let path = cfg.session_path.clone();
    let ended = async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tick.tick().await;
            // Exit only when the helper removes the file: systemd's path unit would start
            // us again at once while it exists. Past its time, requests are refused anyway.
            match read_session(&path) {
                Some(s) => watch.set_session(s),
                None => break,
            }
        }
        tracing::info!("sign-in session ended; exiting");
    };
    axum::serve(listener, router(proxy))
        .with_graceful_shutdown(ended)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use tower::ServiceExt;

    /// A pretend hotel portal on loopback.
    async fn fake_portal() -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let signed_in = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s1 = signed_in.clone();
        let s2 = signed_in.clone();
        let app = Router::new()
            .route(
                "/nm",
                get(move || {
                    let s = s1.clone();
                    async move {
                        if s.load(std::sync::atomic::Ordering::SeqCst) {
                            (StatusCode::OK, "NetworkManager is online\n").into_response()
                        } else {
                            redirect(StatusCode::FOUND, &format!("http://{addr}/splash?from=nm"))
                        }
                    }
                }),
            )
            .route(
                "/splash",
                get(move || async move {
                    let mut r = (
                        [(header::CONTENT_TYPE, "text/html")],
                        format!(
                            "<form action=\"/login\" method=post><input name=room></form>\
                             <a href=\"http://{addr}/terms\">terms</a>"
                        ),
                    )
                        .into_response();
                    r.headers_mut().append(
                        header::SET_COOKIE,
                        HeaderValue::from_static("sid=s3; Path=/; Secure; SameSite=None"),
                    );
                    r.headers_mut().insert(
                        header::CONTENT_SECURITY_POLICY,
                        HeaderValue::from_static("default-src 'self'"),
                    );
                    r
                }),
            )
            .route(
                "/login",
                post(move |headers: HeaderMap, body: String| {
                    let s = s2.clone();
                    async move {
                        let cookie = headers
                            .get(header::COOKIE)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let origin = headers
                            .get(header::ORIGIN)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        if cookie == "sid=s3"
                            && body == "room=101"
                            && origin == format!("http://{addr}")
                        {
                            s.store(true, std::sync::atomic::Ordering::SeqCst);
                            redirect(StatusCode::SEE_OTHER, "/welcome")
                        } else {
                            (
                                StatusCode::FORBIDDEN,
                                format!("cookie={cookie} body={body} origin={origin}"),
                            )
                                .into_response()
                        }
                    }
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    fn session(expires_at: u64) -> PortalSession {
        PortalSession {
            interface: "lo".into(),
            network: Some("Hotel <WiFi>".into()),
            local_addresses: vec![],
            dns: vec![],
            refused: vec!["10.12.194.0/28".into()],
            expires_at,
        }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "10.12.194.1:8098");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let res = app
            .clone()
            .oneshot(b.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    #[tokio::test]
    async fn signs_in_through_the_proxy() {
        let addr = fake_portal().await;
        let proxy = Proxy::new(
            session(now_unix() + 600),
            true,
            Some(format!("http://{addr}/nm")),
        );
        let app = router(proxy);

        // Start: the probe is intercepted, so the browser goes to the proxied probe.
        let (s, h, _) = call(&app, "GET", "/", &[], "").await;
        assert_eq!(s, StatusCode::FOUND);
        let loc = h[header::LOCATION].to_str().unwrap().to_string();
        assert_eq!(loc, format!("/_p/http/{addr}/nm"));

        // The portal redirects to its splash page: rewritten onto the proxy.
        let (s, h, _) = call(&app, "GET", &loc, &[], "").await;
        assert_eq!(s, StatusCode::FOUND);
        let loc = h[header::LOCATION].to_str().unwrap().to_string();
        assert_eq!(loc, format!("/_p/http/{addr}/splash?from=nm"));

        let (s, h, body) = call(&app, "GET", &loc, &[], "").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            body.contains(&format!("action=\"/_p/http/{addr}/login\"")),
            "{body}"
        );
        assert!(
            body.contains(&format!("href=\"/_p/http/{addr}/terms\"")),
            "{body}"
        );
        assert!(h.get(header::CONTENT_SECURITY_POLICY).is_none());
        let cookies: Vec<_> = h
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        assert!(
            cookies.contains(&format!("sid=s3; Path=/_p/http/{addr}/; SameSite=Lax")),
            "{cookies:?}"
        );
        assert!(cookies
            .iter()
            .any(|c| c.starts_with("sc_portal_site=http/127.0.0.1:")));

        // Submit the form, as the browser would (cookie scoped to the proxied path).
        let referer = format!("http://10.12.194.1:8098/_p/http/{addr}/splash");
        let (s, h, body) = call(
            &app,
            "POST",
            &format!("/_p/http/{addr}/login"),
            &[
                ("cookie", "sid=s3; sc_portal_site=http/x"),
                ("origin", "http://10.12.194.1:8098"),
                ("referer", &referer),
                ("content-type", "application/x-www-form-urlencoded"),
            ],
            "room=101",
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            h[header::LOCATION],
            format!("/_p/http/{addr}/welcome").as_str()
        );

        // A script's root-relative request finds its site from the referer.
        let (s, h, _) = call(&app, "GET", "/api/status", &[("referer", &referer)], "").await;
        assert_eq!(s, StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            h[header::LOCATION],
            format!("/_p/http/{addr}/api/status").as_str()
        );

        // Signed in: the start page says so (and escapes the network name).
        let (s, _, body) = call(&app, "GET", "/", &[], "").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            body.contains("Hotel &lt;WiFi&gt; is letting the Sidecar through"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn refuses_rebinding_the_pi_and_expired_sessions() {
        let addr = fake_portal().await;
        let app = router(Proxy::new(session(now_unix() + 600), true, None));

        let req = Request::builder()
            .uri("/")
            .header("host", "evil.example:8098")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::MISDIRECTED_REQUEST
        );

        let (s, _, body) = call(&app, "GET", "/_p/http/10.12.194.1/api/vault", &[], "").await;
        assert_eq!(s, StatusCode::BAD_GATEWAY);
        assert!(body.contains("doesn&#39;t go to"), "{body}");

        let (s, _, _) = call(&app, "GET", "/somewhere", &[], "").await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        // Outside development mode, loopback is refused too.
        let strict = router(Proxy::new(session(now_unix() + 600), false, None));
        let (s, _, _) = call(&strict, "GET", &format!("/_p/http/{addr}/nm"), &[], "").await;
        assert_eq!(s, StatusCode::BAD_GATEWAY);

        let expired = router(Proxy::new(session(now_unix() - 1), true, None));
        let (s, _, _) = call(&expired, "GET", "/", &[], "").await;
        assert_eq!(s, StatusCode::GONE);
    }

    #[test]
    fn session_file() {
        let dir = std::env::temp_dir().join(format!("sc-portal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("session.json");
        assert!(load_session(&p).is_none());
        std::fs::write(
            &p,
            serde_json::to_string(&session(now_unix() + 60)).unwrap(),
        )
        .unwrap();
        assert_eq!(load_session(&p).unwrap().interface, "lo");
        std::fs::write(
            &p,
            serde_json::to_string(&session(now_unix() - 60)).unwrap(),
        )
        .unwrap();
        assert!(load_session(&p).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
