//! NetBird through its daemon's HTTP/JSON socket (NetBird client 0.75 or later, enabled with
//! `netbird service install --enable-json-socket`). Every call is
//! `POST /daemon.DaemonService/<Method>` with a protobuf-JSON body.

use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

pub const DEFAULT_SOCKET: &str = "/var/run/netbird-http.sock";
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

async fn call(socket: &Path, method: &str, body: &Value, timeout: Duration) -> Result<Value> {
    let fut = async {
        let mut stream = UnixStream::connect(socket).await.with_context(|| {
            format!(
                "NetBird isn't running, or its JSON socket is off (could not open {}). \
                 Install NetBird and run: netbird service reconfigure --enable-json-socket",
                socket.display()
            )
        })?;
        let body = body.to_string();
        let req = format!(
            "POST /daemon.DaemonService/{method} HTTP/1.0\r\nHost: localhost\r\n\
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
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| anyhow!("NetBird did not answer in time"))?
}

fn parse_response(raw: &[u8]) -> Result<Value> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed response from NetBird"))?;
    let head = String::from_utf8_lossy(&raw[..end]);
    let status_line = head.lines().next().unwrap_or_default().to_string();
    let code = status_line.split_whitespace().nth(1).unwrap_or_default();
    let body = &raw[end + 4..];
    let v: Value = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(body).context("unexpected JSON from NetBird")?
    };
    if !code.starts_with('2') {
        let msg = v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("request failed");
        bail!("NetBird answered {code}: {msg}");
    }
    Ok(v)
}

/// NetBird's status word: `Connected`, `Idle`, `NeedsLogin`, `LoginFailed`, `Connecting`, ...
pub async fn status(socket: &Path) -> Result<String> {
    let v = call(socket, "Status", &json!({}), Duration::from_secs(5)).await?;
    Ok(v.get("status")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_string())
}

pub fn is_up(status: &str) -> bool {
    matches!(status, "Connected" | "Connecting")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginOutcome {
    pub needs_browser: bool,
    pub auth_url: Option<String>,
    pub user_code: Option<String>,
}

pub fn login_body(setup_key: Option<&str>, management_url: Option<&str>) -> Value {
    let mut b = json!({ "hostname": "sidecar" });
    if let Some(k) = setup_key {
        b["setupKey"] = json!(k);
    }
    if let Some(u) = management_url {
        b["managementUrl"] = json!(u);
    }
    b
}

pub fn parse_login(v: &Value) -> LoginOutcome {
    let s = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    LoginOutcome {
        needs_browser: v.get("needsSSOLogin").and_then(Value::as_bool) == Some(true),
        auth_url: s("verificationURIComplete").or_else(|| s("verificationURI")),
        user_code: s("userCode"),
    }
}

pub async fn login(
    socket: &Path,
    setup_key: Option<&str>,
    management_url: Option<&str>,
) -> Result<LoginOutcome> {
    let v = call(
        socket,
        "Login",
        &login_body(setup_key, management_url),
        Duration::from_secs(30),
    )
    .await?;
    Ok(parse_login(&v))
}

/// Waits (up to 10 minutes) for the browser sign-in to finish, then connects.
pub async fn finish_browser_login(socket: &Path, user_code: &str) -> Result<()> {
    call(
        socket,
        "WaitSSOLogin",
        &json!({ "userCode": user_code, "hostname": "sidecar" }),
        Duration::from_secs(600),
    )
    .await?;
    up(socket).await
}

pub async fn up(socket: &Path) -> Result<()> {
    call(
        socket,
        "Up",
        &json!({ "async": true }),
        Duration::from_secs(15),
    )
    .await?;
    Ok(())
}

pub async fn down(socket: &Path) -> Result<()> {
    call(socket, "Down", &json!({}), Duration::from_secs(15)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses() {
        let v = parse_response(b"HTTP/1.0 200 OK\r\n\r\n{\"status\":\"Connected\"}").unwrap();
        assert_eq!(v["status"], "Connected");
        assert_eq!(
            parse_response(b"HTTP/1.0 200 OK\r\n\r\n").unwrap(),
            json!({})
        );
        let e = parse_response(
            b"HTTP/1.0 403 Forbidden\r\n\r\n{\"code\":7,\"message\":\"permission denied\"}",
        )
        .unwrap_err();
        assert!(e.to_string().contains("permission denied"));
    }

    #[test]
    fn login_parsing() {
        let o = parse_login(&json!({
            "needsSSOLogin": true, "userCode": "ABCD-EFGH",
            "verificationURI": "https://login.netbird.io/activate",
            "verificationURIComplete": "https://login.netbird.io/activate?user_code=ABCD-EFGH"
        }));
        assert!(o.needs_browser);
        assert_eq!(o.user_code.as_deref(), Some("ABCD-EFGH"));
        assert!(o.auth_url.unwrap().contains("user_code"));
        assert!(!parse_login(&json!({})).needs_browser);
        let b = login_body(Some("KEY"), Some("https://nb.example.net"));
        assert_eq!(b["setupKey"], "KEY");
        assert_eq!(b["managementUrl"], "https://nb.example.net");
        assert!(login_body(None, None).get("setupKey").is_none());
    }
}
