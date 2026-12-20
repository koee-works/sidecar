//! SSH sessions for the Remote page: the browser runs a terminal (xterm.js) and talks to
//! this module over a WebSocket; this module is the SSH client (russh).
//!
//! WebSocket messages:
//! - binary, both ways: terminal bytes.
//! - text, browser to Sidecar (JSON): `{"t":"resize","cols","rows"}`,
//!   `{"t":"hostkey","accept":bool}`, `{"t":"answer","value":"..."}` (password or other
//!   prompt), `{"t":"cancel"}`.
//! - text, Sidecar to browser (JSON): `{"t":"status","text"}`, `{"t":"hostkey",...}` (asks
//!   the person to trust a new server), `{"t":"prompt","text","echo","retry"}`,
//!   `{"t":"ready"}`, `{"t":"error","text"}`, `{"t":"exit","code"}`.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::ssh_key::HashAlg;
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::ChannelMsg;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex};
use zeroize::Zeroizing;

use crate::remote::{self, HostKeyCheck, Ticket};
use crate::AppState;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the person has to answer a question (trust this server? password?).
const ANSWER_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_PASSWORD_TRIES: usize = 3;

#[derive(Debug, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum FromBrowser {
    Resize { cols: u32, rows: u32 },
    Hostkey { accept: bool },
    Answer { value: String },
    Cancel,
}

enum Incoming {
    Input(Vec<u8>),
    Control(FromBrowser),
    Closed,
}

/// The browser end, shared by the handshake (host key and password questions) and the
/// session loop.
#[derive(Clone)]
struct Browser {
    out: mpsc::Sender<Message>,
    incoming: Arc<Mutex<mpsc::Receiver<Incoming>>>,
}

impl Browser {
    async fn send(&self, v: Value) {
        let _ = self.out.send(Message::Text(v.to_string().into())).await;
    }

    async fn status(&self, text: &str) {
        self.send(json!({"t": "status", "text": text})).await;
    }

    async fn error(&self, text: &str) {
        self.send(json!({"t": "error", "text": text})).await;
    }

    /// Waits for the next control message, skipping keystrokes typed meanwhile.
    async fn next_control(&self) -> Option<FromBrowser> {
        let mut rx = self.incoming.lock().await;
        let wait = async {
            loop {
                match rx.recv().await {
                    Some(Incoming::Control(FromBrowser::Resize { .. })) => continue,
                    Some(Incoming::Control(c)) => return Some(c),
                    Some(Incoming::Input(_)) => continue,
                    Some(Incoming::Closed) | None => return None,
                }
            }
        };
        tokio::time::timeout(ANSWER_TIMEOUT, wait)
            .await
            .ok()
            .flatten()
    }

    /// Asks for a password or another prompt's answer. `None` if they cancelled or left.
    async fn ask(&self, text: &str, echo: bool, retry: bool) -> Option<Zeroizing<String>> {
        self.send(json!({"t": "prompt", "text": text, "echo": echo, "retry": retry}))
            .await;
        match self.next_control().await {
            Some(FromBrowser::Answer { value }) => Some(Zeroizing::new(value)),
            _ => None,
        }
    }
}

struct Handler {
    state: Arc<AppState>,
    host: String,
    port: u16,
    browser: Browser,
}

impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = match server_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(cert) => cert.public_key().clone().into(),
        };
        let algorithm = key.algorithm().as_str().to_string();
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let check = {
            let (state, host, alg, fp) = (
                self.state.clone(),
                self.host.clone(),
                algorithm.clone(),
                fingerprint.clone(),
            );
            let port = self.port;
            tokio::task::spawn_blocking(move || {
                remote::check_host_key(&state.vault, &host, port, &alg, &fp)
            })
            .await
        };
        let previous = match check {
            Ok(Ok(HostKeyCheck::Trusted)) => return Ok(true),
            Ok(Ok(HostKeyCheck::Unknown)) => None,
            Ok(Ok(HostKeyCheck::Changed { previous })) => Some(previous),
            Ok(Err(e)) => {
                self.browser.error(&e.to_string()).await;
                return Ok(false);
            }
            Err(_) => return Ok(false),
        };
        if let Some(previous) = &previous {
            // OpenSSH refuses outright here, and so do we: the person must remove the old
            // key on purpose (Remote > Trusted servers) after checking with the server.
            self.browser
                .send(json!({
                    "t": "hostkey", "changed": true, "host": self.host, "port": self.port,
                    "algorithm": algorithm, "fingerprint": fingerprint, "previous": previous,
                }))
                .await;
            return Ok(false);
        }
        self.browser
            .send(json!({
                "t": "hostkey", "changed": false, "host": self.host, "port": self.port,
                "algorithm": algorithm, "fingerprint": fingerprint,
            }))
            .await;
        match self.browser.next_control().await {
            Some(FromBrowser::Hostkey { accept: true }) => {
                let (state, host, port) = (self.state.clone(), self.host.clone(), self.port);
                let saved = tokio::task::spawn_blocking(move || {
                    remote::trust_host_key(&state.vault, &host, port, &algorithm, &fingerprint)
                })
                .await;
                if !matches!(saved, Ok(Ok(()))) {
                    self.browser
                        .error("Couldn't save the server's key in the vault.")
                        .await;
                    return Ok(false);
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

/// Runs one SSH session until either side ends it or the vault locks.
pub async fn run(state: Arc<AppState>, ticket: Ticket, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(64);
    let (in_tx, in_rx) = mpsc::channel::<Incoming>(256);

    let writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            if sink.send(m).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let reader = tokio::spawn(async move {
        while let Some(Ok(m)) = stream.next().await {
            let item = match m {
                Message::Binary(b) => Incoming::Input(b.to_vec()),
                Message::Text(t) => match serde_json::from_str::<FromBrowser>(t.as_str()) {
                    Ok(c) => Incoming::Control(c),
                    Err(_) => continue,
                },
                Message::Close(_) => break,
                _ => continue,
            };
            if in_tx.send(item).await.is_err() {
                return;
            }
        }
        let _ = in_tx.send(Incoming::Closed).await;
    });

    let browser = Browser {
        out: out_tx,
        incoming: Arc::new(Mutex::new(in_rx)),
    };
    let mut locks = state.vault.lock_events();
    locks.borrow_and_update();
    tokio::select! {
        r = session(state.clone(), ticket, browser.clone()) => {
            if let Err(msg) = r {
                browser.error(&msg).await;
            }
        }
        _ = locks.changed() => {
            browser.error("The vault locked, so the session ended.").await;
        }
    }
    drop(browser);
    reader.abort();
    let _ = writer.await;
}

async fn session(state: Arc<AppState>, ticket: Ticket, browser: Browser) -> Result<(), String> {
    browser
        .status(&format!(
            "Connecting to {}:{}\u{2026}",
            ticket.host, ticket.port
        ))
        .await;
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 4,
        inactivity_timeout: None,
        ..Default::default()
    });
    let handler = Handler {
        state: state.clone(),
        host: ticket.host.clone(),
        port: ticket.port,
        browser: browser.clone(),
    };
    let tcp = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio::net::TcpStream::connect((ticket.host.as_str(), ticket.port)),
    )
    .await
    .map_err(|_| unreachable_msg(&ticket, "it didn't answer in time"))?
    .map_err(|e| unreachable_msg(&ticket, &e.to_string()))?;
    let _ = tcp.set_nodelay(true);
    let mut handle = client::connect_stream(config, tcp, handler)
        .await
        .map_err(|e| match e {
            russh::Error::UnknownKey => {
                "Not connected: the server's identity wasn't trusted.".to_string()
            }
            other => format!("The SSH handshake failed: {other}"),
        })?;

    browser.status("Signing in\u{2026}").await;
    sign_in(&mut handle, &ticket, &browser).await?;

    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| format!("The server wouldn't open a session: {e}"))?;
    channel
        .request_pty(false, "xterm-256color", ticket.cols, ticket.rows, 0, 0, &[])
        .await
        .map_err(|e| format!("The server refused a terminal: {e}"))?;
    channel
        .request_shell(false)
        .await
        .map_err(|e| format!("The server refused a shell: {e}"))?;
    if let Some(id) = &ticket.connection_id {
        let (state, id) = (state.clone(), id.clone());
        tokio::task::spawn_blocking(move || {
            let _ = remote::mark_used(&state.vault, &id);
        });
    }
    drop(ticket);
    browser.send(json!({"t": "ready"})).await;

    let (mut read, write) = channel.split();
    let mut incoming = browser.incoming.lock().await;
    let mut last_touch = std::time::Instant::now();
    let mut exited = false;
    loop {
        tokio::select! {
            msg = read.wait() => match msg {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    if browser.out.send(Message::Binary(data)).await.is_err() {
                        break;
                    }
                }
                // The exit status usually comes between EOF and close.
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    browser.send(json!({"t": "exit", "code": exit_status})).await;
                    exited = true;
                }
                Some(ChannelMsg::Close) | None => {
                    if !exited {
                        browser.send(json!({"t": "exit"})).await;
                    }
                    break;
                }
                Some(_) => {}
            },
            item = incoming.recv() => match item {
                Some(Incoming::Input(bytes)) => {
                    if write.data_bytes(bytes).await.is_err() {
                        break;
                    }
                    // Typing keeps the vault from locking for being idle.
                    if last_touch.elapsed() > Duration::from_secs(30) {
                        state.vault.touch();
                        last_touch = std::time::Instant::now();
                    }
                }
                Some(Incoming::Control(FromBrowser::Resize { cols, rows })) => {
                    let _ = write
                        .window_change(cols.clamp(10, 500), rows.clamp(4, 300), 0, 0)
                        .await;
                }
                Some(Incoming::Control(FromBrowser::Cancel)) | Some(Incoming::Closed) | None => break,
                Some(Incoming::Control(_)) => {}
            },
        }
    }
    drop(incoming);
    let _ = write.close().await;
    let _ = handle
        .disconnect(russh::Disconnect::ByApplication, "", "en")
        .await;
    Ok(())
}

fn unreachable_msg(t: &Ticket, why: &str) -> String {
    format!(
        "Couldn't reach {}:{} ({why}). Check the address, that the computer is on, and that \
         the Sidecar's VPN is connected if it's at home.",
        t.host, t.port
    )
}

async fn sign_in(
    handle: &mut client::Handle<Handler>,
    ticket: &Ticket,
    browser: &Browser,
) -> Result<(), String> {
    let user = ticket.username.clone();
    let failed = |e: russh::Error| format!("Sign-in failed: {e}");

    if let Some(key) = &ticket.key {
        let hash = handle
            .best_supported_rsa_hash()
            .await
            .map_err(failed)?
            .flatten();
        let res = handle
            .authenticate_publickey(
                user.clone(),
                PrivateKeyWithHashAlg::new(Arc::new(key.clone()), hash),
            )
            .await
            .map_err(failed)?;
        return match res {
            AuthResult::Success => Ok(()),
            AuthResult::Failure { .. } => Err(format!(
                "The server didn't accept the Sidecar's key for {user}. Add the key's public line \
                 to ~/.ssh/authorized_keys on that computer (Remote > SSH keys > Copy)."
            )),
        };
    }

    let mut password = ticket.password.clone();
    for attempt in 0..MAX_PASSWORD_TRIES {
        let pw = match password.take() {
            Some(p) => p,
            None => match browser.ask("Password", false, attempt > 0).await {
                Some(p) => p,
                None => return Err("Sign-in cancelled.".into()),
            },
        };
        let res = handle
            .authenticate_password(user.clone(), pw.as_str())
            .await
            .map_err(failed)?;
        match res {
            AuthResult::Success => return Ok(()),
            AuthResult::Failure {
                remaining_methods, ..
            } => {
                // Many servers only take passwords through keyboard-interactive (PAM), and
                // that is also where one-time codes are asked for.
                let offers_kbd = remaining_methods
                    .iter()
                    .any(|m| matches!(m, russh::MethodKind::KeyboardInteractive));
                if offers_kbd && keyboard_interactive(handle, &user, &pw, browser).await? {
                    return Ok(());
                }
            }
        }
    }
    Err(format!("The server didn't accept the password for {user}."))
}

/// Answers keyboard-interactive prompts: the password for the first hidden prompt, the
/// person for anything else (such as a one-time code).
async fn keyboard_interactive(
    handle: &mut client::Handle<Handler>,
    user: &str,
    password: &str,
    browser: &Browser,
) -> Result<bool, String> {
    let failed = |e: russh::Error| format!("Sign-in failed: {e}");
    let mut res = handle
        .authenticate_keyboard_interactive_start(user, None)
        .await
        .map_err(failed)?;
    let mut used_password = false;
    for _ in 0..8 {
        match res {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                let mut answers = Vec::with_capacity(prompts.len());
                for p in prompts {
                    let looks_like_password =
                        !p.echo && p.prompt.to_ascii_lowercase().contains("password");
                    if !used_password && (looks_like_password || (!p.echo && answers.is_empty())) {
                        used_password = true;
                        answers.push(password.to_string());
                    } else {
                        let text = p.prompt.trim().trim_end_matches(':').to_string();
                        match browser.ask(&text, p.echo, false).await {
                            Some(a) => answers.push(a.to_string()),
                            None => return Err("Sign-in cancelled.".into()),
                        }
                    }
                }
                res = handle
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                    .map_err(failed)?;
            }
        }
    }
    Ok(false)
}
