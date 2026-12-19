//! Changing Tailscale through tailscaled's LocalAPI: on/off, login link, preferences.

use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use sidecar_net::vpn::TailscalePrefs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

/// One HTTP/1.0 request over the LocalAPI socket. tailscaled requires the
/// `Sec-Tailscale: localapi` header on requests that change state.
async fn call(socket: &Path, method: &str, path: &str, body: Option<&Value>) -> Result<Vec<u8>> {
    let fut = async {
        let mut stream = UnixStream::connect(socket).await.with_context(|| {
            format!(
                "Tailscale isn't running (could not open {}). Install it and start tailscaled.",
                socket.display()
            )
        })?;
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.0\r\nHost: local-tailscaled.sock\r\nSec-Tailscale: localapi\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await?;
        let mut raw = Vec::new();
        (&mut stream)
            .take(MAX_RESPONSE_BYTES)
            .read_to_end(&mut raw)
            .await?;
        split(&raw)
    };
    tokio::time::timeout(Duration::from_secs(10), fut)
        .await
        .map_err(|_| anyhow!("Tailscale did not answer within 10 seconds"))?
}

fn split(raw: &[u8]) -> Result<Vec<u8>> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed response from tailscaled"))?;
    let head = String::from_utf8_lossy(&raw[..end]);
    let status_line = head.lines().next().unwrap_or_default().to_string();
    let code = status_line.split_whitespace().nth(1).unwrap_or_default();
    let body = raw[end + 4..].to_vec();
    if !code.starts_with('2') {
        bail!(
            "tailscaled answered {status_line}: {}",
            String::from_utf8_lossy(&body).trim()
        );
    }
    Ok(body)
}

pub async fn prefs(socket: &Path) -> Result<TailscalePrefs> {
    let body = call(socket, "GET", "/localapi/v0/prefs", None).await?;
    let v: Value = serde_json::from_slice(&body).context("unexpected prefs JSON")?;
    Ok(TailscalePrefs::from_json(&v))
}

pub async fn patch_prefs(socket: &Path, patch: &Value) -> Result<()> {
    call(socket, "PATCH", "/localapi/v0/prefs", Some(patch)).await?;
    Ok(())
}

async fn status_value(socket: &Path) -> Result<Value> {
    let body = call(socket, "GET", "/localapi/v0/status?peers=false", None).await?;
    serde_json::from_slice(&body).context("unexpected status JSON")
}

fn state_and_url(v: &Value) -> (String, Option<String>) {
    let state = v
        .get("BackendState")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let url = v
        .get("AuthURL")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (state, url)
}

/// Turns Tailscale on; starts an interactive login if needed and waits briefly for its link.
pub async fn up(socket: &Path) -> Result<(String, Option<String>)> {
    patch_prefs(
        socket,
        &json!({"WantRunning": true, "WantRunningSet": true}),
    )
    .await?;
    let (mut state, mut url) = state_and_url(&status_value(socket).await?);
    if state == "NeedsLogin" && url.is_none() {
        call(socket, "POST", "/localapi/v0/login-interactive", None).await?;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            (state, url) = state_and_url(&status_value(socket).await?);
            if url.is_some() || state != "NeedsLogin" {
                break;
            }
        }
    }
    Ok((state, url))
}

pub fn want_running_patch(on: bool) -> Value {
    json!({"WantRunning": on, "WantRunningSet": true})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_accepts_2xx_only() {
        assert_eq!(split(b"HTTP/1.0 200 OK\r\n\r\n{}").unwrap(), b"{}");
        assert_eq!(split(b"HTTP/1.0 204 No Content\r\n\r\n").unwrap(), b"");
        assert!(split(b"HTTP/1.0 403 Forbidden\r\n\r\nnope").is_err());
        assert!(split(b"garbage").is_err());
    }

    #[test]
    fn state_parsing() {
        let (s, u) = state_and_url(
            &json!({"BackendState":"NeedsLogin","AuthURL":"https://login.tailscale.com/a/x"}),
        );
        assert_eq!(s, "NeedsLogin");
        assert_eq!(u.as_deref(), Some("https://login.tailscale.com/a/x"));
        let (_, u) = state_and_url(&json!({"BackendState":"Running","AuthURL":""}));
        assert_eq!(u, None);
    }
}
