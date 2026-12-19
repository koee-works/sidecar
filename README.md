# Sidecar

Sidecar is a pocket Linux server you flash onto a Raspberry Pi. Plug it into any computer
over USB-C and it shows up as a network adapter. It serves your own apps and data to that
computer's browser, and it connects you securely to your home services. The host computer
is treated like a peripheral: nothing needs to be installed on it.

This repository holds the first prototype, for a Pi 4 and a Windows host:

- USB gadget networking with the official `rpi-usb-gadget` package
- Caddy as the front door, with Authelia sign-in
- `sidecar-web`, an unprivileged Rust web app (dashboard and API)
- `sidecar-helper`, a small privileged Rust helper with a fixed set of actions: list Wi-Fi
  networks (NetworkManager) and report Tailscale status

AI will be an optional add-on module, never part of the core.

## Start here

- [Set up the Pi and test from Windows](docs/pi-setup.md)
- [Architecture](docs/architecture.md)
- [Host connection](docs/host-connection.md): USB link, trusted HTTPS, files, clipboard, printing, screen capture, links

## Layout

```
crates/sidecar-proto    request/response types shared by the web app and the helper
crates/sidecar-helper   privileged helper (Unix socket, NetworkManager, Tailscale)
crates/sidecar-web      web app and dashboard
crates/sidecar-hostlink connection to the host computer (page at /host/)
deploy/install.sh       installer for the Pi
deploy/gadget/          driver-free USB gadget (opt-in)
deploy/                 Caddy, Authelia and systemd files used by the installer
```
