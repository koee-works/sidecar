# Remote: SSH and remote desktop

The Remote page reaches computers and servers you own, from whatever computer the Sidecar is
plugged into. Nothing is installed on that computer: the session runs in its browser, and the
Sidecar does the connecting. With the Sidecar's VPN up (Tailscale and friends, see
[networking.md](networking.md)), that includes machines at home.

| Kind | In the browser | On the Sidecar |
| :-- | :-- | :-- |
| SSH | [xterm.js](https://xtermjs.org/) terminal | `src/ssh.rs`, an SSH client built on [russh](https://crates.io/crates/russh) |
| RDP (Windows Remote Desktop, xrdp) | [guacamole-common-js](https://guacamole.apache.org/) draws the screen | `guacd` (Apache Guacamole's proxy daemon), driven by `src/guac.rs` |
| VNC (Mac Screen Sharing, x11vnc, wayvnc, ...) | same | same |

```
 host browser                    Sidecar (Pi)                               your computer
 ┌─────────────┐   wss (Caddy,   ┌────────────┐  SSH                         ┌──────────┐
 │ xterm.js    │◀─ Authelia) ───▶│ sidecar-web│─────────────────────────────▶│ sshd     │
 │ guac client │                 │  ssh.rs    │  Guacamole    ┌───────┐ RDP/ │ RDP, VNC │
 └─────────────┘                 │  guac.rs   │──────────────▶│ guacd │─VNC─▶│          │
                                 └────────────┘ 127.0.0.1:4822└───────┘      └──────────┘
```

## Secrets stay on the Sidecar

- Saved connections, passwords, SSH keys and trusted host keys are files in the vault
  (`remote/connections`, `remote/keys`, `remote/known-hosts`), encrypted like notes.
- The browser never receives a saved password or a private key. To connect, it asks for a
  ticket (`POST /api/remote/sessions`); the Sidecar fills the ticket from the vault, keeps it
  in memory for at most 60 seconds, and the WebSocket takes it once.
- "Ask each time" passwords are typed into the page, sent once with the ticket request (SSH
  asks over the WebSocket instead, so a wrong password can be retried) and never stored.
- Locking the vault (by hand, idle timeout, or unplugging the host) drops waiting tickets and
  ends every open session. Typing in a session counts as activity for the idle timer.
- SSH keys are made on the Sidecar (Ed25519) or imported. A passphrase-protected key is
  decrypted once at import; the vault keeps it encrypted from then on. "Copy public key"
  gives the `authorized_keys` line.

## Trust

- **SSH host keys:** the first connection to a server shows its SHA-256 fingerprint and asks.
  Trusted keys are listed under Trusted servers. A changed key is refused outright, as
  OpenSSH does; remove the old key on purpose to connect again.
- **RDP certificates:** Windows uses a self-signed certificate unless someone set up another,
  so "Accept the computer's own certificate" is on by default. The Debian guacd (1.3.0) has
  no certificate pinning. Over Tailscale the connection is also inside the VPN's encryption.
- **WebSockets** are GET requests, which the CSRF middleware lets through, so both session
  endpoints check `Sec-Fetch-Site`/`Origin` themselves. Another site can't open a session with
  the owner's cookie.

## guacd

- Debian package `guacd` (1.3.0 on bookworm and trixie), with its RDP and VNC plugins.
  `deploy/systemd/guacd-sidecar.conf` pins it to `127.0.0.1:4822`, sandboxes it and caps its
  memory at 1 GB.
- `sidecar-web` does guacd's handshake itself (`select`, `args`, `size`, `connect`), so the
  browser never sees the arguments, then passes whole Guacamole instructions both ways and
  answers the browser's keep-alive pings.
- Turned off on purpose: audio (CPU on the Pi, bandwidth on the USB link), drive redirection,
  printing and SFTP inside desktop sessions.
- Remote screens are sized in CSS pixels, not device pixels: a little softer on high-DPI
  laptops, up to four times less work for the Pi.
- Without guacd, SSH still works and the page says remote desktop is off.
- Later: guacamole-server 1.5+ (newer FreeRDP, certificate pinning, audio) would need building
  from source for the image.

## Limits

- At most 4 sessions at once (`remote::MAX_SESSIONS`): each RDP session costs guacd tens of MB.
- The terminal draws with WebGL when the browser has a real GPU. On software WebGL it uses
  xterm's DOM renderer, which can't use inline styles under Sidecar's strict CSP, so 24-bit
  colours and contrast fixes are skipped there.
- xterm.js writes some CSS into `<style>` elements, which the CSP blocks. While a terminal is
  open, `remote/terminal.js` hands it inert elements and copies their rules into constructed
  stylesheets instead.
- No file transfer over SSH (SFTP) yet, no port forwarding, no SSH agent forwarding.

## Third-party browser code

`design/vendor.json` pins xterm.js, its fit and WebGL add-ons, and guacamole-common-js by npm
integrity hash. `python3 design/build_vendor.py` downloads, verifies and copies them into
`crates/sidecar-web/static/vendor/` (committed; `--check` verifies). They load only when a
session opens.

## Checked so far (in the cloud, not on a Pi)

- SSH to OpenSSH 9.6: password, keyboard-interactive with a retry after a wrong password,
  an Ed25519 key made on the Sidecar, host key prompt, colours, exit, vault lock mid-session.
- VNC to x11vnc with a saved password; typing reaches the remote screen.
- RDP to xrdp 0.9.24 with user name and password; full desktop session.
- Memory on x86 with one SSH session and guacd idle: sidecar-web about 24 MB, guacd about
  15 MB. Measure on the Pi 4 (see the hardware checklist).

## Hardware checklist

- [ ] `guacd` installs from the image and listens on 127.0.0.1:4822 only.
- [ ] RDP to Windows 11 Pro (NLA), and VNC to macOS Screen Sharing.
- [ ] Memory and CPU of guacd during a 1080p RDP session over the USB link.
- [ ] SSH and RDP to a home machine over Tailscale, with the kill switch on.
