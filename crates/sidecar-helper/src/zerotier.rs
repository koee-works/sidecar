//! ZeroTier One's local service API (HTTP on 127.0.0.1:9993, token in `authtoken.secret`).

use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use sidecar_net::zerotier::{join_body, ZtNetwork};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const DEFAULT_HOME: &str = "/var/lib/zerotier-one";
const ADDR: &str = "127.0.0.1:9993";
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

fn token(home: &Path) -> Result<String> {
    let path = home.join("authtoken.secret");
    let t = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "ZeroTier isn't installed or running (could not read {})",
            path.display()
        )
    })?;
    let t = t.trim().to_string();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_alphanumeric()) {
        bail!("unexpected ZeroTier token format");
    }
    Ok(t)
}

async fn call(home: &Path, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    let token = token(home)?;
    let fut = async {
        let mut stream = TcpStream::connect(ADDR)
            .await
            .context("ZeroTier isn't running (nothing on 127.0.0.1:9993)")?;
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nX-ZT1-Auth: {token}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await?;
        let mut raw = Vec::new();
        (&mut stream)
            .take(MAX_RESPONSE_BYTES)
            .read_to_end(&mut raw)
            .await?;
        parse_response(&raw)
    };
    tokio::time::timeout(Duration::from_secs(10), fut)
        .await
        .map_err(|_| anyhow!("ZeroTier did not answer in time"))?
}

fn parse_response(raw: &[u8]) -> Result<Value> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed response from ZeroTier"))?;
    let head = String::from_utf8_lossy(&raw[..end]);
    let code = head
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let body = &raw[end + 4..];
    if !code.starts_with('2') {
        bail!(
            "ZeroTier answered {code}: {}",
            String::from_utf8_lossy(body).trim()
        );
    }
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(body).context("unexpected JSON from ZeroTier")
}

/// This device's ZeroTier address (what a network admin authorizes).
pub async fn node_address(home: &Path) -> Result<String> {
    let v = call(home, "GET", "/status", None).await?;
    Ok(v.get("address")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string())
}

pub async fn networks(home: &Path) -> Result<Vec<ZtNetwork>> {
    let v = call(home, "GET", "/network", None).await?;
    Ok(v.as_array()
        .map(|a| a.iter().filter_map(ZtNetwork::from_json).collect())
        .unwrap_or_default())
}

pub async fn network(home: &Path, id: &str) -> Result<Option<ZtNetwork>> {
    Ok(networks(home).await?.into_iter().find(|n| n.id == id))
}

pub async fn join(home: &Path, id: &str, allow_default: bool) -> Result<()> {
    call(
        home,
        "POST",
        &format!("/network/{id}"),
        Some(&join_body(allow_default)),
    )
    .await?;
    Ok(())
}

pub async fn leave(home: &Path, id: &str) -> Result<()> {
    call(home, "DELETE", &format!("/network/{id}"), None).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses() {
        assert_eq!(
            parse_response(b"HTTP/1.1 200 OK\r\n\r\n{\"address\":\"a1b2c3d4e5\"}").unwrap()
                ["address"],
            "a1b2c3d4e5"
        );
        assert_eq!(
            parse_response(b"HTTP/1.1 200 OK\r\n\r\n").unwrap(),
            Value::Null
        );
        assert!(parse_response(b"HTTP/1.1 401 Unauthorized\r\n\r\n").is_err());
    }

    #[test]
    fn token_file() {
        let dir = std::env::temp_dir().join(format!("zt-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(token(&dir).is_err());
        std::fs::write(dir.join("authtoken.secret"), "abc123xyz\n").unwrap();
        assert_eq!(token(&dir).unwrap(), "abc123xyz");
        std::fs::write(dir.join("authtoken.secret"), "bad token\r\nX: y").unwrap();
        assert!(token(&dir).is_err(), "no header injection");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
