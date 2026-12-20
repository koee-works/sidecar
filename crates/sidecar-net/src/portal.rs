//! Signing in to captive portals (hotel and cafe Wi-Fi login pages), the pure parts.
//!
//! A portal network joins fine but answers every web request with its own sign-in page until
//! someone accepts its terms or signs in. NetworkManager's connectivity check notices that
//! (`portal`), and the uplink supervisor stops using the link. To get past it the user opens
//! the sign-in page **in the host computer's browser, through the Sidecar**:
//!
//! - The helper writes a short-lived [`PortalSession`] file. A separate, unprivileged
//!   process (`sidecar-portal`) starts from it and listens on the USB link only, at
//!   `http://<USB address>:8098/`, a different origin from the dashboard, so the portal's
//!   pages and scripts can never touch the dashboard or its sign-in cookie.
//! - It fetches each page from the portal network itself (its sockets are bound to that
//!   interface and resolve names through that network's DNS server), and rewrites links,
//!   redirects and cookies so the browser stays on the proxy. The host's own connection is
//!   never used, so the login lands on the Sidecar's side.
//! - It refuses destinations on the Pi itself or the USB link, so a portal page can't use it
//!   to reach the dashboard's internals.
//! - The session ends when the network lets the Pi through, when the user stops it, or
//!   after [`SESSION_TTL`].
//!
//! Rewriting is best effort: plain forms and redirects (most portals) work; a page that
//! builds absolute URLs in scripts may not. Host sharing over USB is the fallback.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cidr::Cidr;

/// Port the sign-in proxy listens on (USB link only; the firewall drops it elsewhere).
pub const PROXY_PORT: u16 = 8098;
/// Where the helper writes the session; `sidecar-portal.path` starts the proxy when it exists.
pub const SESSION_FILE: &str = "/run/sidecar-portal/session.json";
/// How long a sign-in session stays open. Opening the page again starts a new one.
pub const SESSION_TTL: Duration = Duration::from_secs(10 * 60);
/// The proxy's systemd cgroup, for the firewall rules that pin it to the portal network.
pub const PROXY_CGROUP: &str = "system.slice/sidecar-portal.service";

/// The connectivity check NetworkManager runs (written to its config by
/// `deploy/sidecar-configure`); the proxy's start page fetches the same URL, which a portal
/// intercepts and answers with its sign-in page.
pub const PROBE_URL: &str = "http://network-test.debian.org/nm";
/// The probe's answer when the network lets traffic through.
pub const PROBE_RESPONSE: &str = "NetworkManager is online";

/// Path prefix of proxied pages: `/_p/<http|https>/<host[:port]>/<path>`.
pub const PREFIX: &str = "/_p/";
/// Cookie naming the last site shown, for requests that arrive without a usable `Referer`.
pub const LAST_SITE_COOKIE: &str = "sc_portal_site";

/// Largest page the proxy passes on (sign-in pages are small).
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Largest form the proxy sends on.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// What the helper hands the proxy. Holds nothing secret: the file is world-readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalSession {
    /// The interface behind the portal, such as `wlan0`.
    pub interface: String,
    /// The network's name (SSID), for the proxy's own pages.
    #[serde(default)]
    pub network: Option<String>,
    /// The Pi's own addresses on that network: never a destination.
    #[serde(default)]
    pub local_addresses: Vec<Ipv4Addr>,
    /// That network's DNS servers (from DHCP).
    #[serde(default)]
    pub dns: Vec<Ipv4Addr>,
    /// Ranges that are never a destination either, such as the USB link's subnet.
    #[serde(default)]
    pub refused: Vec<String>,
    /// Unix time the session ends.
    pub expires_at: u64,
}

impl PortalSession {
    pub fn expired(&self, now_unix: u64) -> bool {
        now_unix >= self.expires_at
    }

    /// May the proxy connect to `ip`? Only ordinary unicast IPv4 addresses that aren't the
    /// Pi itself or a refused range.
    pub fn destination_allowed(&self, ip: IpAddr) -> bool {
        let IpAddr::V4(v4) = ip else {
            return false;
        };
        if v4.is_loopback()
            || v4.is_unspecified()
            || v4.is_broadcast()
            || v4.is_multicast()
            || v4.is_link_local()
            || v4.octets()[0] == 0
            || self.local_addresses.contains(&v4)
        {
            return false;
        }
        !self
            .refused
            .iter()
            .filter_map(|c| c.parse::<Cidr>().ok())
            .any(|c| c.contains(ip))
    }
}

/// The website a proxied path points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub https: bool,
    /// Lower-case host name or IPv4 address.
    pub host: String,
    pub port: Option<u16>,
}

impl Site {
    pub fn scheme(&self) -> &'static str {
        if self.https {
            "https"
        } else {
            "http"
        }
    }

    pub fn default_port(&self) -> u16 {
        if self.https {
            443
        } else {
            80
        }
    }

    pub fn port_or_default(&self) -> u16 {
        self.port.unwrap_or(self.default_port())
    }

    /// `host` or `host:port` (port left out when it's the scheme's default).
    pub fn authority(&self) -> String {
        match self.port {
            Some(p) if p != self.default_port() => format!("{}:{p}", self.host),
            _ => self.host.clone(),
        }
    }

    /// `/_p/https/host`
    pub fn prefix(&self) -> String {
        format!("{PREFIX}{}/{}", self.scheme(), self.authority())
    }

    /// `https://host`
    pub fn origin(&self) -> String {
        format!("{}://{}", self.scheme(), self.authority())
    }

    /// Parses `host` or `host:port`. Host names are letters, digits, `-` and `.`; IPv6
    /// literals aren't supported.
    pub fn parse_authority(https: bool, authority: &str) -> Option<Site> {
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p.parse::<u16>().ok().filter(|p| *p != 0)?)),
            None => (authority, None),
        };
        let host = host.to_ascii_lowercase();
        let host = host.trim_end_matches('.').to_string();
        if !valid_host(&host) {
            return None;
        }
        let mut site = Site { https, host, port };
        if site.port == Some(site.default_port()) {
            site.port = None;
        }
        Some(site)
    }

    /// Parses an absolute `http://` or `https://` URL into the site and the rest
    /// (path, query; fragment dropped). The rest always starts with `/`.
    pub fn split_url(url: &str) -> Option<(Site, String)> {
        let (https, rest) = if let Some(r) = strip_prefix_ci(url, "https://") {
            (true, r)
        } else {
            (false, strip_prefix_ci(url, "http://")?)
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        // user:pass@host is never needed for a sign-in page.
        if authority.contains('@') {
            return None;
        }
        let site = Site::parse_authority(https, authority)?;
        let mut path = rest[end..].to_string();
        if let Some(i) = path.find('#') {
            path.truncate(i);
        }
        if !path.starts_with('/') {
            path.insert(0, '/');
        }
        Some((site, path))
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    // Byte-wise: `prefix` is ASCII, so a match ends on a character boundary.
    let n = prefix.len();
    if s.len() >= n && s.as_bytes()[..n].eq_ignore_ascii_case(prefix.as_bytes()) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Host names and IPv4 addresses the proxy accepts.
pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// Turns an absolute URL into the proxy path for it, or `None` for URLs the proxy can't
/// carry (other schemes, IPv6 literals, credentials).
pub fn to_proxy_path(url: &str) -> Option<String> {
    let (site, rest) = Site::split_url(url)?;
    Some(format!("{}{rest}", site.prefix()))
}

/// Splits a request path (with query) on the proxy into the site and the upstream path.
pub fn from_proxy_path(path_and_query: &str) -> Option<(Site, String)> {
    let rest = path_and_query.strip_prefix(PREFIX)?;
    let (scheme, rest) = rest.split_once('/')?;
    let https = match scheme {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let site = Site::parse_authority(https, &rest[..end])?;
    let mut path = rest[end..].to_string();
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    Some((site, path))
}

/// The site a stray root-relative request (`/login`, made by a script) belongs to: the one
/// in the `Referer` if it is a proxied page, else the last site the proxy showed.
pub fn site_for_stray(referer: Option<&str>, last_site_cookie: Option<&str>) -> Option<Site> {
    if let Some(r) = referer {
        // Only the path matters; the referer's origin is the proxy itself.
        let path = r
            .find("://")
            .and_then(|i| r[i + 3..].find('/').map(|j| &r[i + 3 + j..]))
            .unwrap_or(r);
        if let Some((site, _)) = from_proxy_path(path) {
            return Some(site);
        }
    }
    let (scheme, authority) = last_site_cookie?.split_once('/')?;
    Site::parse_authority(scheme == "https", authority)
        .filter(|_| scheme == "https" || scheme == "http")
}

/// Value for [`LAST_SITE_COOKIE`]: `https/host`.
pub fn last_site_value(site: &Site) -> String {
    format!("{}/{}", site.scheme(), site.authority())
}

/// Maps a proxied `Referer` or `Origin` header back to what the upstream site expects.
pub fn upstream_referer(referer: &str) -> Option<String> {
    let path = referer
        .find("://")
        .and_then(|i| referer[i + 3..].find('/').map(|j| &referer[i + 3 + j..]))?;
    let (site, rest) = from_proxy_path(path)?;
    Some(format!("{}{rest}", site.origin()))
}

/// Rewrites a `Location` header from `site`.
pub fn rewrite_location(location: &str, site: &Site) -> String {
    let l = location.trim();
    if let Some(p) = to_proxy_path(l) {
        return p;
    }
    if let Some(rest) = l.strip_prefix("//") {
        return to_proxy_path(&format!("{}://{rest}", site.scheme())).unwrap_or_else(|| l.into());
    }
    if l.starts_with('/') && !l.starts_with(PREFIX) {
        return format!("{}{l}", site.prefix());
    }
    // Relative ("next.html", "?a=b"): resolves against the proxied path already.
    l.to_string()
}

/// Rewrites a `Set-Cookie` header from `site` so the browser keeps it for that site's
/// proxied paths only, over plain HTTP.
pub fn rewrite_set_cookie(value: &str, site: &Site) -> Option<String> {
    let mut parts = value.split(';').map(str::trim);
    let pair = parts.next()?;
    let name = pair.split('=').next()?.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(LAST_SITE_COOKIE) {
        return None;
    }
    let mut out = vec![pair.to_string()];
    let mut path = String::from("/");
    for attr in parts {
        let (k, v) = attr.split_once('=').unwrap_or((attr, ""));
        match k.trim().to_ascii_lowercase().as_str() {
            // Host-only on the proxy; the browser side is plain HTTP.
            "domain" | "secure" | "partitioned" => {}
            "path" => {
                let v = v.trim();
                if v.starts_with('/') {
                    path = v.to_string();
                }
            }
            "samesite" => out.push("SameSite=Lax".into()),
            _ => out.push(attr.to_string()),
        }
    }
    out.insert(1, format!("Path={}{}", site.prefix(), path));
    Some(out.join("; "))
}

/// Request cookies for the upstream site: everything except the proxy's own.
pub fn upstream_cookies(cookie_header: &str) -> Option<String> {
    let kept: Vec<&str> = cookie_header
        .split(';')
        .map(str::trim)
        .filter(|c| {
            !c.is_empty()
                && !c
                    .split('=')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case(LAST_SITE_COOKIE)
        })
        .collect();
    (!kept.is_empty()).then(|| kept.join("; "))
}

/// Reads the proxy's own cookie from a `Cookie` header.
pub fn last_site_cookie(cookie_header: &str) -> Option<&str> {
    cookie_header.split(';').map(str::trim).find_map(|c| {
        let (k, v) = c.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case(LAST_SITE_COOKIE)
            .then_some(v.trim())
    })
}

/// Content types whose links get rewritten.
pub fn rewritable(content_type: &str) -> bool {
    let ct = content_type.to_ascii_lowercase();
    ct.starts_with("text/html")
        || ct.starts_with("application/xhtml")
        || ct.starts_with("text/css")
        || ct.contains("javascript")
        || ct.contains("json")
}

/// Rewrites links in a page, style sheet or script from `site`:
///
/// - absolute `http://` and `https://` URLs (also JSON-escaped `https:\/\/`) become proxy
///   paths, so links to the portal's other hosts work too;
/// - protocol-relative `//host/x` and root-relative `/x` in `href`, `src`, `action`,
///   `formaction`, `poster`, `data` attributes and CSS `url()` get the site's prefix.
///
/// Relative links (`next.html`) already resolve against the proxied path.
pub fn rewrite_body(text: &str, site: &Site) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &text[i..];
        // Absolute URLs.
        if let Some((https, skip, escaped)) = absolute_at(rest) {
            let after = &rest[skip..];
            let host_len = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_'))
                .count();
            let authority = &after[..host_len];
            if host_len > 0 {
                if let Some(s) = Site::parse_authority(https, authority) {
                    let sep = if escaped { "\\/" } else { "/" };
                    out.push_str(&format!("{sep}_p{sep}{}{sep}{}", s.scheme(), s.authority()));
                    i += skip + host_len;
                    continue;
                }
            }
        }
        // Attribute or url() values starting with "/".
        if let Some(prefix_len) = link_value_start(rest) {
            out.push_str(&rest[..prefix_len]);
            let value = &rest[prefix_len..];
            if let Some(r) = value.strip_prefix("//") {
                let host_len = r
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
                    .count();
                if let Some(s) = Site::parse_authority(site.https, &r[..host_len]) {
                    out.push_str(&s.prefix());
                    i += prefix_len + 2 + host_len;
                    continue;
                }
            } else if value.starts_with('/') && !value.starts_with(PREFIX) {
                out.push_str(&site.prefix());
            }
            i += prefix_len;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// At the start of `s`: `http://`, `https://` or their JSON-escaped forms. Returns
/// (https, length of the scheme part, escaped).
fn absolute_at(s: &str) -> Option<(bool, usize, bool)> {
    let b = s.as_bytes();
    if b.len() < 7 || !(b[0] == b'h' || b[0] == b'H') {
        return None;
    }
    for (pat, https, escaped) in [
        ("https://", true, false),
        ("http://", false, false),
        ("https:\\/\\/", true, true),
        ("http:\\/\\/", false, true),
    ] {
        if strip_prefix_ci(s, pat).is_some() {
            return Some((https, pat.len(), escaped));
        }
    }
    None
}

/// At the start of `s`: a link attribute (`href=`, `src="` ...) or CSS `url(`, positioned
/// so the value follows. Returns the length up to the value.
fn link_value_start(s: &str) -> Option<usize> {
    const ATTRS: &[&str] = &["href", "src", "action", "formaction", "poster", "data"];
    let lower_starts = |p: &str| strip_prefix_ci(s, p).is_some();
    if lower_starts("url(") {
        let mut n = 4;
        let b = s.as_bytes();
        if n < b.len() && (b[n] == b'"' || b[n] == b'\'') {
            n += 1;
        }
        return Some(n);
    }
    for a in ATTRS {
        if lower_starts(a) {
            let b = s.as_bytes();
            let mut n = a.len();
            if n < b.len() && b[n] == b'=' {
                n += 1;
                if n < b.len() && (b[n] == b'"' || b[n] == b'\'') {
                    n += 1;
                }
                return Some(n);
            }
        }
    }
    None
}

/// Is the probe's answer the "online" one (the network lets the Pi through)?
pub fn probe_says_online(status: u16, body: &[u8]) -> bool {
    status == 200 && String::from_utf8_lossy(body).trim() == PROBE_RESPONSE
}

// ---------------------------------------------------------------- DNS

/// A DNS query for the A records of `name`, with recursion desired.
pub fn dns_query(id: u16, name: &str) -> Option<Vec<u8>> {
    if !valid_host(name) || name.parse::<Ipv4Addr>().is_ok() {
        return None;
    }
    let mut q = Vec::with_capacity(18 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    Some(q)
}

/// The A records in a DNS answer to the query with `id`.
pub fn dns_parse_a(resp: &[u8], id: u16) -> Result<Vec<Ipv4Addr>, String> {
    if resp.len() < 12 {
        return Err("short DNS answer".into());
    }
    if u16::from_be_bytes([resp[0], resp[1]]) != id {
        return Err("DNS answer to another query".into());
    }
    if resp[2] & 0x80 == 0 {
        return Err("not a DNS answer".into());
    }
    let rcode = resp[3] & 0x0f;
    if rcode == 3 {
        return Err("no such name".into());
    }
    if rcode != 0 {
        return Err(format!("DNS server error {rcode}"));
    }
    let qd = u16::from_be_bytes([resp[4], resp[5]]) as usize;
    let an = u16::from_be_bytes([resp[6], resp[7]]) as usize;
    let mut p = 12;
    for _ in 0..qd {
        p = skip_name(resp, p)?;
        p += 4;
    }
    let mut out = Vec::new();
    for _ in 0..an {
        p = skip_name(resp, p)?;
        if p + 10 > resp.len() {
            return Err("truncated DNS answer".into());
        }
        let rtype = u16::from_be_bytes([resp[p], resp[p + 1]]);
        let class = u16::from_be_bytes([resp[p + 2], resp[p + 3]]);
        let len = u16::from_be_bytes([resp[p + 8], resp[p + 9]]) as usize;
        p += 10;
        if p + len > resp.len() {
            return Err("truncated DNS answer".into());
        }
        if rtype == 1 && class == 1 && len == 4 {
            out.push(Ipv4Addr::new(
                resp[p],
                resp[p + 1],
                resp[p + 2],
                resp[p + 3],
            ));
        }
        p += len;
    }
    if out.is_empty() {
        return Err("no IPv4 address for that name".into());
    }
    Ok(out)
}

fn skip_name(b: &[u8], mut p: usize) -> Result<usize, String> {
    loop {
        let len = *b.get(p).ok_or("truncated DNS name")? as usize;
        if len == 0 {
            return Ok(p + 1);
        }
        if len & 0xc0 == 0xc0 {
            // Compression pointer: two bytes, ends the name.
            return if p + 1 < b.len() {
                Ok(p + 2)
            } else {
                Err("truncated DNS name".into())
            };
        }
        p += 1 + len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(url_prefix: &str) -> Site {
        Site::split_url(url_prefix).unwrap().0
    }

    fn session() -> PortalSession {
        PortalSession {
            interface: "wlan0".into(),
            network: Some("Hotel".into()),
            local_addresses: vec![Ipv4Addr::new(192, 168, 7, 23)],
            dns: vec![Ipv4Addr::new(192, 168, 7, 1)],
            refused: vec!["10.12.194.0/28".into(), "100.64.0.0/10".into()],
            expires_at: 1000,
        }
    }

    #[test]
    fn destinations() {
        let s = session();
        let ok = |a: [u8; 4]| s.destination_allowed(IpAddr::V4(Ipv4Addr::from(a)));
        assert!(ok([192, 168, 7, 1]), "the portal's gateway");
        assert!(ok([1, 1, 1, 1]));
        assert!(ok([172, 16, 0, 5]));
        assert!(!ok([127, 0, 0, 1]));
        assert!(!ok([0, 0, 0, 0]));
        assert!(!ok([192, 168, 7, 23]), "the Pi itself");
        assert!(!ok([10, 12, 194, 1]), "the USB link");
        assert!(!ok([100, 100, 100, 100]), "Tailscale");
        assert!(!ok([169, 254, 169, 254]));
        assert!(!ok([224, 0, 0, 1]));
        assert!(!ok([255, 255, 255, 255]));
        assert!(!s.destination_allowed("::1".parse().unwrap()));
        assert!(s.expired(1000) && !s.expired(999));
    }

    #[test]
    fn proxy_paths_round_trip() {
        assert_eq!(
            to_proxy_path("https://Login.Hotel.example/auth?x=1#frag").as_deref(),
            Some("/_p/https/login.hotel.example/auth?x=1")
        );
        assert_eq!(
            to_proxy_path("http://192.168.7.1:8002").as_deref(),
            Some("/_p/http/192.168.7.1:8002/")
        );
        assert_eq!(
            to_proxy_path("https://h.example:443/a").as_deref(),
            Some("/_p/https/h.example/a")
        );
        assert_eq!(to_proxy_path("ftp://h.example/"), None);
        assert_eq!(to_proxy_path("http://user:pw@h.example/"), None);
        assert_eq!(to_proxy_path("http://[::1]/"), None);
        assert_eq!(to_proxy_path("javascript:alert(1)"), None);

        let (s, p) = from_proxy_path("/_p/https/login.hotel.example/auth?x=1").unwrap();
        assert_eq!(
            (s.https, s.host.as_str(), s.port),
            (true, "login.hotel.example", None)
        );
        assert_eq!(p, "/auth?x=1");
        let (s, p) = from_proxy_path("/_p/http/192.168.7.1:8002").unwrap();
        assert_eq!((s.port, p.as_str()), (Some(8002), "/"));
        let (s, p) = from_proxy_path("/_p/http/h.example?q").unwrap();
        assert_eq!((s.host.as_str(), p.as_str()), ("h.example", "/?q"));
        assert!(from_proxy_path("/_p/file/x/").is_none());
        assert!(from_proxy_path("/_p/http/bad host/").is_none());
        assert!(from_proxy_path("/_p/http/h.example:0/").is_none());
        assert!(from_proxy_path("/other").is_none());
    }

    #[test]
    fn stray_requests_find_their_site() {
        let s = site_for_stray(
            Some("http://10.12.194.1:8098/_p/https/portal.example/login"),
            None,
        )
        .unwrap();
        assert_eq!(s.origin(), "https://portal.example");
        let s = site_for_stray(None, Some("http/192.168.7.1:8002")).unwrap();
        assert_eq!(s.origin(), "http://192.168.7.1:8002");
        assert!(site_for_stray(Some("http://10.12.194.1:8098/"), None).is_none());
        assert!(site_for_stray(None, Some("gopher/x")).is_none());
        assert_eq!(
            last_site_value(&site("https://portal.example:8443/")),
            "https/portal.example:8443"
        );
        assert_eq!(
            upstream_referer("http://10.12.194.1:8098/_p/https/portal.example/login?a=1")
                .as_deref(),
            Some("https://portal.example/login?a=1")
        );
        assert_eq!(upstream_referer("http://10.12.194.1:8098/"), None);
    }

    #[test]
    fn locations() {
        let s = site("http://192.168.7.1/");
        assert_eq!(
            rewrite_location("https://portal.example/login?next=http%3A%2F%2Fx", &s),
            "/_p/https/portal.example/login?next=http%3A%2F%2Fx"
        );
        assert_eq!(
            rewrite_location("/splash", &s),
            "/_p/http/192.168.7.1/splash"
        );
        assert_eq!(
            rewrite_location("//cdn.example/x", &s),
            "/_p/http/cdn.example/x"
        );
        assert_eq!(rewrite_location("next.html", &s), "next.html");
        assert_eq!(rewrite_location("/_p/http/a/b", &s), "/_p/http/a/b");
    }

    #[test]
    fn cookies() {
        let s = site("https://portal.example/");
        assert_eq!(
            rewrite_set_cookie(
                "sid=abc; Domain=.portal.example; Path=/auth; Secure; HttpOnly; SameSite=None",
                &s
            )
            .as_deref(),
            Some("sid=abc; Path=/_p/https/portal.example/auth; HttpOnly; SameSite=Lax")
        );
        assert_eq!(
            rewrite_set_cookie("a=1", &s).as_deref(),
            Some("a=1; Path=/_p/https/portal.example/")
        );
        assert_eq!(rewrite_set_cookie("sc_portal_site=evil", &s), None);
        assert_eq!(
            upstream_cookies("a=1; sc_portal_site=https/x; b=2").as_deref(),
            Some("a=1; b=2")
        );
        assert_eq!(upstream_cookies("sc_portal_site=https/x"), None);
        assert_eq!(
            last_site_cookie("a=1; sc_portal_site=https/x"),
            Some("https/x")
        );
    }

    #[test]
    fn bodies() {
        let s = site("http://192.168.7.1:8002/");
        let html = r#"<a href="https://portal.example/terms">t</a>
<form action="/login" method=post><img src='/logo.png'><img src="//cdn.example/a.png">
<a href="next.html">n</a><style>body{background:url(/bg.png)}</style>
<script>var u = "https:\/\/api.portal.example\/v1"; fetch("http://192.168.7.1:8002/ok")</script>
<a href="/_p/http/x/y">already</a> Write to HTTPS://Upper.Example now"#;
        let out = rewrite_body(html, &s);
        assert!(
            out.contains(r#"href="/_p/https/portal.example/terms""#),
            "{out}"
        );
        assert!(
            out.contains(r#"action="/_p/http/192.168.7.1:8002/login""#),
            "{out}"
        );
        assert!(
            out.contains(r#"src='/_p/http/192.168.7.1:8002/logo.png'"#),
            "{out}"
        );
        assert!(out.contains(r#"src="/_p/http/cdn.example/a.png""#), "{out}");
        assert!(out.contains(r#"href="next.html""#), "{out}");
        assert!(
            out.contains("url(/_p/http/192.168.7.1:8002/bg.png)"),
            "{out}"
        );
        assert!(
            out.contains(r#""\/_p\/https\/api.portal.example\/v1""#),
            "{out}"
        );
        assert!(
            out.contains(r#"fetch("/_p/http/192.168.7.1:8002/ok")"#),
            "{out}"
        );
        assert!(out.contains(r#"href="/_p/http/x/y""#), "{out}");
        assert!(out.contains("/_p/https/upper.example now"), "{out}");
        // Non-ASCII text survives.
        assert_eq!(rewrite_body("Café ✓", &s), "Café ✓");
        assert!(rewritable("text/html; charset=utf-8"));
        assert!(rewritable("application/javascript"));
        assert!(!rewritable("image/png"));
    }

    #[test]
    fn probe() {
        assert!(probe_says_online(200, b"NetworkManager is online\n"));
        assert!(!probe_says_online(
            200,
            b"<html>Welcome to Hotel WiFi</html>"
        ));
        assert!(!probe_says_online(302, b""));
    }

    #[test]
    fn dns() {
        let q = dns_query(0x1234, "portal.example").unwrap();
        assert_eq!(&q[..2], &[0x12, 0x34]);
        assert_eq!(&q[12..], b"\x06portal\x07example\x00\x00\x01\x00\x01");
        assert!(dns_query(1, "1.2.3.4").is_none());
        assert!(dns_query(1, "bad name").is_none());

        // Answer: CNAME then A, with compression pointers.
        let mut r = q.clone();
        r[2] = 0x81;
        r[3] = 0x80;
        r[7] = 2; // ANCOUNT
        r.extend_from_slice(&[0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 60, 0, 4, 1, b'x', 0xc0, 12]);
        r.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 168, 7, 1]);
        assert_eq!(
            dns_parse_a(&r, 0x1234).unwrap(),
            vec![Ipv4Addr::new(192, 168, 7, 1)]
        );
        assert!(dns_parse_a(&r, 0x9999).is_err());
        let mut nx = q.clone();
        nx[2] = 0x81;
        nx[3] = 0x83;
        assert_eq!(dns_parse_a(&nx, 0x1234).unwrap_err(), "no such name");
        assert!(dns_parse_a(&r[..r.len() - 3], 0x1234).is_err());
    }
}
