//! Remote desktop (RDP and VNC) for the Remote page, through Apache Guacamole's `guacd`.
//!
//! guacd runs on the Sidecar, listens on localhost only, and does the RDP or VNC work. The
//! browser runs guacamole-common-js, which draws the screen and sends keys and the mouse.
//! This module sits between them:
//!
//! 1. It does guacd's handshake itself (`select`, `args`, `size`, ..., `connect`), filling in
//!    the host, user and password from the ticket. The browser never sees the password.
//! 2. It then passes Guacamole instructions both ways, whole instructions per WebSocket
//!    message, answering the browser's keep-alive pings itself.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::remote::{self, Kind, Ticket};
use crate::AppState;

pub const DEFAULT_GUACD: &str = "127.0.0.1:4822";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
/// Largest instruction we buffer before giving up (guacd sends images in small blobs).
const MAX_PENDING: usize = 8 * 1024 * 1024;

/// Where guacd listens (`SIDECAR_GUACD`).
pub fn guacd_addr() -> String {
    std::env::var("SIDECAR_GUACD").unwrap_or_else(|_| DEFAULT_GUACD.to_string())
}

/// Whether guacd answers, for the Remote page to say if desktops work.
pub async fn available() -> bool {
    matches!(
        tokio::time::timeout(Duration::from_millis(400), TcpStream::connect(guacd_addr())).await,
        Ok(Ok(_))
    )
}

// ------------------------------------------------------------------------ protocol

/// One Guacamole element: `LENGTH.VALUE`, length in Unicode characters.
fn element(out: &mut String, value: &str) {
    out.push_str(&value.chars().count().to_string());
    out.push('.');
    out.push_str(value);
}

pub fn instruction(opcode: &str, args: &[&str]) -> String {
    let mut s = String::new();
    element(&mut s, opcode);
    for a in args {
        s.push(',');
        element(&mut s, a);
    }
    s.push(';');
    s
}

/// Length of the longest prefix of `buf` made of complete instructions.
/// `Err` if the data isn't Guacamole protocol.
pub fn complete_prefix(buf: &[u8]) -> Result<usize, &'static str> {
    let mut i = 0;
    let mut done = 0;
    loop {
        // Length digits.
        let start = i;
        while i < buf.len() && buf[i].is_ascii_digit() {
            i += 1;
        }
        if i == buf.len() {
            return Ok(done);
        }
        if i == start || i - start > 9 || buf[i] != b'.' {
            return Err("bad element length");
        }
        let len: usize = std::str::from_utf8(&buf[start..i])
            .unwrap()
            .parse()
            .map_err(|_| "bad element length")?;
        i += 1;
        // Skip `len` characters (UTF-8 lead bytes).
        let mut chars = 0;
        while chars < len {
            if i >= buf.len() {
                return Ok(done);
            }
            i += 1;
            while i < buf.len() && (buf[i] & 0xC0) == 0x80 {
                i += 1;
            }
            chars += 1;
        }
        // A trailing continuation byte may still be on its way.
        if i >= buf.len() {
            return Ok(done);
        }
        match buf[i] {
            b',' => i += 1,
            b';' => {
                i += 1;
                done = i;
            }
            _ => return Err("bad element terminator"),
        }
    }
}

/// Splits one complete instruction into its elements.
pub fn parse(instr: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = instr;
    loop {
        let dot = rest.find('.')?;
        let len: usize = rest[..dot].parse().ok()?;
        let after = &rest[dot + 1..];
        let end = after
            .char_indices()
            .nth(len)
            .map(|(i, _)| i)
            .unwrap_or(after.len());
        out.push(after[..end].to_string());
        let term = after[end..].chars().next()?;
        rest = &after[end + 1..];
        match term {
            ',' => continue,
            ';' => return Some(out),
            _ => return None,
        }
    }
}

/// Reads instructions from guacd during the handshake.
struct Reader {
    buf: Vec<u8>,
}

impl Reader {
    async fn next(&mut self, tcp: &mut TcpStream) -> anyhow::Result<Vec<String>> {
        loop {
            let n = complete_prefix(&self.buf).map_err(|e| anyhow::anyhow!(e))?;
            if n > 0 {
                // Take just the first instruction.
                let first = first_instruction_len(&self.buf[..n]);
                let raw: Vec<u8> = self.buf.drain(..first).collect();
                let s = String::from_utf8(raw)?;
                return parse(&s).ok_or_else(|| anyhow::anyhow!("bad instruction from guacd"));
            }
            let mut chunk = [0u8; 8192];
            let r = tcp.read(&mut chunk).await?;
            if r == 0 {
                anyhow::bail!("guacd closed the connection");
            }
            self.buf.extend_from_slice(&chunk[..r]);
            if self.buf.len() > MAX_PENDING {
                anyhow::bail!("instruction too large");
            }
        }
    }
}

fn first_instruction_len(buf: &[u8]) -> usize {
    // Grow the window until it holds exactly one complete instruction.
    let mut end = 1;
    while end <= buf.len() {
        if let Ok(n) = complete_prefix(&buf[..end]) {
            if n > 0 {
                return n;
            }
        }
        end += 1;
    }
    buf.len()
}

/// guacd's value for each argument it asked for.
fn arg_value(name: &str, t: &Ticket, offered_version: &str) -> String {
    let password = t.password.as_ref().map(|p| p.as_str()).unwrap_or("");
    let v = match (t.kind, name) {
        (_, n) if n.starts_with("VERSION_") => offered_version,
        (_, "hostname") => &t.host,
        (_, "port") => return t.port.to_string(),
        (_, "username") => &t.username,
        (_, "password") => password,
        (Kind::Rdp, "domain") => &t.domain,
        (Kind::Rdp, "security") => t.security.as_str(),
        (Kind::Rdp, "ignore-cert") => {
            if t.ignore_cert {
                "true"
            } else {
                ""
            }
        }
        // Follow the browser window's size when it changes.
        (Kind::Rdp, "resize-method") => "display-update",
        (Kind::Rdp, "enable-font-smoothing") => "true",
        // Sound would cost the Pi CPU and the USB link bandwidth; off for now.
        (Kind::Rdp, "disable-audio") => "true",
        (Kind::Vnc, "disable-audio") => "true",
        // Nothing that lets the remote computer reach into the Sidecar.
        (Kind::Rdp, "enable-drive") | (Kind::Rdp, "enable-printing") => "",
        (Kind::Rdp, "enable-sftp") | (Kind::Vnc, "enable-sftp") => "",
        _ => "",
    };
    v.to_string()
}

async fn handshake(t: &Ticket) -> anyhow::Result<(TcpStream, Reader, String)> {
    let mut tcp = TcpStream::connect(guacd_addr())
        .await
        .map_err(|_| anyhow::anyhow!("guacd"))?;
    let _ = tcp.set_nodelay(true);
    let mut reader = Reader { buf: Vec::new() };
    let protocol = match t.kind {
        Kind::Rdp => "rdp",
        Kind::Vnc => "vnc",
        Kind::Ssh => anyhow::bail!("not a desktop connection"),
    };
    tcp.write_all(instruction("select", &[protocol]).as_bytes())
        .await?;
    let args = reader.next(&mut tcp).await?;
    if args.first().map(String::as_str) != Some("args") {
        anyhow::bail!("guacd answered {:?} instead of args", args.first());
    }
    let names = &args[1..];
    let offered = names
        .iter()
        .find(|n| n.starts_with("VERSION_"))
        .cloned()
        .unwrap_or_default();
    let (w, h, dpi) = (t.width.to_string(), t.height.to_string(), t.dpi.to_string());
    let mut hello = String::new();
    hello.push_str(&instruction("size", &[&w, &h, &dpi]));
    hello.push_str(&instruction("audio", &[]));
    hello.push_str(&instruction("video", &[]));
    hello.push_str(&instruction(
        "image",
        &["image/jpeg", "image/png", "image/webp"],
    ));
    if !t.timezone.is_empty() {
        hello.push_str(&instruction("timezone", &[&t.timezone]));
    }
    let values: Vec<String> = names.iter().map(|n| arg_value(n, t, &offered)).collect();
    let refs: Vec<&str> = values.iter().map(String::as_str).collect();
    hello.push_str(&instruction("connect", &refs));
    let hello = zeroize::Zeroizing::new(hello);
    tcp.write_all(hello.as_bytes()).await?;
    let ready = reader.next(&mut tcp).await?;
    match ready.first().map(String::as_str) {
        Some("ready") => Ok((tcp, reader, ready.get(1).cloned().unwrap_or_default())),
        Some("error") => anyhow::bail!("{}", ready.get(1).cloned().unwrap_or_default()),
        other => anyhow::bail!("guacd answered {other:?} instead of ready"),
    }
}

/// Sends a Guacamole error the browser library shows, then closes.
async fn fail(socket: &mut WebSocket, msg: &str) {
    // 519 = "upstream not found" (the remote computer); the text is what people see.
    let _ = socket
        .send(Message::Text(instruction("error", &[msg, "519"]).into()))
        .await;
    let _ = socket.close().await;
}

/// Runs one desktop session until either side ends it or the vault locks.
pub async fn run(state: Arc<AppState>, ticket: Ticket, mut socket: WebSocket) {
    let started = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&ticket)).await;
    let (tcp, reader, connection_id) = match started {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            let text = e.to_string();
            let msg = if text == "guacd" {
                "Remote desktop isn't running on the Sidecar (guacd). See Remote > Help."
                    .to_string()
            } else {
                tracing::info!(
                    "remote desktop to {}:{} failed: {text}",
                    ticket.host,
                    ticket.port
                );
                format!(
                    "Couldn't connect to {}:{}. Check the address, the user name and password, \
                     and that the Sidecar's VPN is connected if it's at home.",
                    ticket.host, ticket.port
                )
            };
            return fail(&mut socket, &msg).await;
        }
        Err(_) => {
            let msg = format!(
                "{}:{} didn't answer in time. Check that it's on and reachable.",
                ticket.host, ticket.port
            );
            return fail(&mut socket, &msg).await;
        }
    };
    if let Some(id) = &ticket.connection_id {
        let (st, id) = (state.clone(), id.clone());
        tokio::task::spawn_blocking(move || {
            let _ = remote::mark_used(&st.vault, &id);
        });
    }
    drop(ticket);

    // The browser library waits for this before it counts the tunnel as open.
    let uuid = uuid_like(&connection_id);
    if socket
        .send(Message::Text(instruction("", &[&uuid]).into()))
        .await
        .is_err()
    {
        return;
    }

    let (mut ws_tx, mut ws_rx) = socket.split();
    let (mut tcp_rx, mut tcp_tx) = tcp.into_split();
    let (echo_tx, mut echo_rx) = tokio::sync::mpsc::channel::<String>(16);
    let notice_tx = echo_tx.clone();

    // guacd -> browser: whole instructions only.
    let mut pending = reader.buf;
    let down = async move {
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let n = complete_prefix(&pending).unwrap_or(usize::MAX);
            if n == usize::MAX {
                break;
            }
            if n > 0 {
                let ready: Vec<u8> = pending.drain(..n).collect();
                // Instruction boundaries are character boundaries, so this is valid UTF-8.
                let text = match String::from_utf8(ready) {
                    Ok(t) => t,
                    Err(_) => break,
                };
                if ws_tx.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            tokio::select! {
                r = tcp_rx.read(&mut chunk) => match r {
                    Ok(0) | Err(_) => break,
                    Ok(r) => {
                        pending.extend_from_slice(&chunk[..r]);
                        if pending.len() > MAX_PENDING {
                            break;
                        }
                    }
                },
                Some(echo) = echo_rx.recv() => {
                    if ws_tx.send(Message::Text(echo.into())).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = ws_tx.close().await;
    };

    // browser -> guacd. Internal instructions (empty opcode) stay here: pings are echoed.
    let touch_state = state.clone();
    let up = async move {
        let mut last_touch = std::time::Instant::now();
        while let Some(Ok(m)) = ws_rx.next().await {
            let text = match m {
                Message::Text(t) => t,
                Message::Close(_) => break,
                _ => continue,
            };
            let s = text.as_str();
            if complete_prefix(s.as_bytes()) != Ok(s.len()) {
                break;
            }
            if s.starts_with("0.,") {
                if parse(s).is_some_and(|e| e.get(1).map(String::as_str) == Some("ping")) {
                    let _ = echo_tx.send(s.to_string()).await;
                }
                continue;
            }
            if tcp_tx.write_all(s.as_bytes()).await.is_err() {
                break;
            }
            // Keys and mouse keep the vault from locking for being idle.
            if (s.starts_with("3.key,") || s.starts_with("5.mouse,"))
                && last_touch.elapsed() > Duration::from_secs(30)
            {
                touch_state.vault.touch();
                last_touch = std::time::Instant::now();
            }
        }
        let _ = tcp_tx.shutdown().await;
    };

    let mut locks = state.vault.lock_events();
    locks.borrow_and_update();
    tokio::pin!(down);
    tokio::pin!(up);
    tokio::select! {
        _ = &mut down => {}
        _ = &mut up => {}
        _ = locks.changed() => {
            // Say why before closing; the browser shows Guacamole errors as they are.
            let msg = instruction("error", &["The vault locked, so the session ended.", "521"]);
            let _ = notice_tx.send(msg).await;
            let _ = tokio::time::timeout(Duration::from_millis(500), &mut down).await;
        }
    }
}

/// guacd's connection id is `$` + a UUID; the browser just needs something unique.
fn uuid_like(connection_id: &str) -> String {
    let id = connection_id.trim_start_matches('$');
    if id.is_empty() {
        "00000000-0000-0000-0000-000000000000".into()
    } else {
        id.chars()
            .filter(|c| c.is_ascii_hexdigit() || *c == '-')
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_by_characters() {
        assert_eq!(instruction("select", &["rdp"]), "6.select,3.rdp;");
        assert_eq!(instruction("", &["ping", "1"]), "0.,4.ping,1.1;");
        assert_eq!(instruction("x", &["h\u{e9}"]), "1.x,2.h\u{e9};");
        assert_eq!(instruction("audio", &[]), "5.audio;");
    }

    #[test]
    fn finds_complete_instructions() {
        let s = "4.sync,3.123;4.size,1.0,";
        assert_eq!(complete_prefix(s.as_bytes()), Ok(13));
        assert_eq!(complete_prefix(b"5.err"), Ok(0));
        assert_eq!(complete_prefix(b""), Ok(0));
        // A ';' inside a value doesn't end the instruction.
        let t = "4.name,3.a;b;";
        assert_eq!(complete_prefix(t.as_bytes()), Ok(t.len()));
        // Multi-byte characters count once, and a split character waits.
        let u = "1.x,2.h\u{e9};";
        assert_eq!(complete_prefix(u.as_bytes()), Ok(u.len()));
        assert_eq!(complete_prefix(&u.as_bytes()[..u.len() - 2]), Ok(0));
        assert!(complete_prefix(b"x.y;").is_err());
        assert!(complete_prefix(b"1.ab;").is_err());
        assert_eq!(
            parse("4.args,13.VERSION_1_5_0,8.hostname;").unwrap(),
            ["args", "VERSION_1_5_0", "hostname"]
        );
        assert_eq!(parse(t).unwrap(), ["name", "a;b"]);
        assert_eq!(first_instruction_len(b"1.a;1.b;"), 4);
    }
}
