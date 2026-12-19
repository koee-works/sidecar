//! Tailscale status through tailscaled's local API (HTTP over a Unix socket).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use sidecar_proto::{TailscaleDevice, TailscaleSummary};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

pub const DEFAULT_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";
const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

pub async fn status(socket: &Path) -> Result<TailscaleSummary> {
    let body = tokio::time::timeout(Duration::from_secs(5), get(socket, "/localapi/v0/status"))
        .await
        .map_err(|_| anyhow!("Tailscale did not answer within 5 seconds"))??;
    parse_status(&body)
}

/// A minimal HTTP/1.0 GET. tailscaled answers HTTP/1.0 without chunking and closes the
/// connection, so reading to EOF gives the whole response.
async fn get(socket: &Path, path: &str) -> Result<Vec<u8>> {
    let mut stream = UnixStream::connect(socket).await.with_context(|| {
        format!(
            "Tailscale isn't running (could not open {}). Install it and start tailscaled.",
            socket.display()
        )
    })?;
    let req = format!("GET {path} HTTP/1.0\r\nHost: local-tailscaled.sock\r\n\r\n");
    stream.write_all(req.as_bytes()).await?;

    let mut raw = Vec::new();
    (&mut stream)
        .take(MAX_RESPONSE_BYTES)
        .read_to_end(&mut raw)
        .await?;
    split_http_response(&raw)
}

fn split_http_response(raw: &[u8]) -> Result<Vec<u8>> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed response from tailscaled"))?;
    let head = std::str::from_utf8(&raw[..end]).context("non-UTF-8 response headers")?;
    let status_line = head.lines().next().unwrap_or_default();
    let code = status_line.split_whitespace().nth(1).unwrap_or_default();
    let body = raw[end + 4..].to_vec();
    if code != "200" {
        let msg = String::from_utf8_lossy(&body);
        bail!("tailscaled answered {status_line}: {}", msg.trim());
    }
    Ok(body)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawStatus {
    #[serde(default)]
    backend_state: String,
    #[serde(rename = "AuthURL", default)]
    auth_url: String,
    #[serde(rename = "Self")]
    self_: Option<RawPeer>,
    #[serde(default)]
    peer: Option<BTreeMap<String, RawPeer>>,
    current_tailnet: Option<RawTailnet>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPeer {
    #[serde(default)]
    host_name: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "OS", default)]
    os: String,
    #[serde(default)]
    online: bool,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawTailnet {
    #[serde(default)]
    name: String,
}

impl From<RawPeer> for TailscaleDevice {
    fn from(p: RawPeer) -> Self {
        TailscaleDevice {
            hostname: p.host_name,
            dns_name: p.dns_name.trim_end_matches('.').to_string(),
            os: p.os,
            online: p.online,
            ips: p.tailscale_ips.unwrap_or_default(),
        }
    }
}

pub fn parse_status(body: &[u8]) -> Result<TailscaleSummary> {
    let raw: RawStatus = serde_json::from_slice(body).context("unexpected status JSON")?;
    let mut peers: Vec<TailscaleDevice> = raw
        .peer
        .unwrap_or_default()
        .into_values()
        .map(Into::into)
        .collect();
    peers.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.hostname.cmp(&b.hostname))
    });
    Ok(TailscaleSummary {
        backend_state: raw.backend_state,
        auth_url: Some(raw.auth_url).filter(|s| !s.is_empty()),
        tailnet: raw
            .current_tailnet
            .map(|t| t.name)
            .filter(|s| !s.is_empty()),
        this_device: raw.self_.map(Into::into),
        peers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = r#"{
      "Version": "1.90.6",
      "BackendState": "Running",
      "AuthURL": "",
      "TailscaleIPs": ["100.101.102.103"],
      "Self": {"HostName": "sidecar", "DNSName": "sidecar.tail1234.ts.net.", "OS": "linux",
               "Online": true, "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1"]},
      "Peer": {
        "nodekey:aa": {"HostName": "nas", "DNSName": "nas.tail1234.ts.net.", "OS": "linux",
                       "Online": false, "TailscaleIPs": ["100.64.0.2"]},
        "nodekey:bb": {"HostName": "desktop", "DNSName": "desktop.tail1234.ts.net.",
                       "OS": "windows", "Online": true, "TailscaleIPs": ["100.64.0.3"]}
      },
      "CurrentTailnet": {"Name": "karl@example.com", "MagicDNSSuffix": "tail1234.ts.net"}
    }"#;

    #[test]
    fn parses_running_status() {
        let s = parse_status(RUNNING.as_bytes()).unwrap();
        assert_eq!(s.backend_state, "Running");
        assert_eq!(s.auth_url, None);
        assert_eq!(s.tailnet.as_deref(), Some("karl@example.com"));
        let me = s.this_device.unwrap();
        assert_eq!(me.dns_name, "sidecar.tail1234.ts.net");
        assert_eq!(me.ips.len(), 2);
        let names: Vec<_> = s.peers.iter().map(|p| p.hostname.as_str()).collect();
        assert_eq!(names, vec!["desktop", "nas"], "online peers first");
    }

    #[test]
    fn parses_needs_login() {
        let body = r#"{"BackendState":"NeedsLogin","AuthURL":"https://login.tailscale.com/a/abc",
                       "Self":{"HostName":"sidecar","DNSName":"","OS":"linux","Online":false,"TailscaleIPs":null},
                       "Peer":null,"CurrentTailnet":null}"#;
        let s = parse_status(body.as_bytes()).unwrap();
        assert_eq!(s.backend_state, "NeedsLogin");
        assert_eq!(
            s.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/abc")
        );
        assert!(s.peers.is_empty());
        assert!(s.this_device.unwrap().ips.is_empty());
    }

    #[test]
    fn splits_http() {
        let raw = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"a\":1}";
        assert_eq!(split_http_response(raw).unwrap(), b"{\"a\":1}");
        let raw = b"HTTP/1.0 403 Forbidden\r\n\r\naccess denied";
        let err = split_http_response(raw).unwrap_err().to_string();
        assert!(
            err.contains("403") && err.contains("access denied"),
            "{err}"
        );
    }
}
