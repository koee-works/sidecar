# Sidecar

Sidecar is a pocket Linux server you flash onto a Raspberry Pi. Plug it into any computer
over USB-C and it shows up as a network adapter. It serves your own apps and data to that
computer's browser, and it connects you securely to your home services. The host computer
is treated like a peripheral: nothing needs to be installed on it.

This repository holds the first prototype, for a Pi 4 and a Windows host:

- USB gadget networking that needs no driver on the host, with a read-only start drive
- Caddy as the front door, with Authelia sign-in
- `sidecar-web`, an unprivileged Rust web app (dashboard and API)
- `sidecar-helper`, a small privileged Rust helper with a fixed set of actions: list Wi-Fi
  networks (NetworkManager) and report Tailscale status

AI will be an optional add-on module, never part of the core.

## Start here

- [Getting started](docs/getting-started.md): from writing the card to signing in for the first time
- [Troubleshooting](docs/troubleshooting.md): startup problems, connection, sign-in, network and recovery
- [The Sidecar image](docs/image.md): what's in it and what happens at first boot
- [Set up the Pi and test from Windows](docs/pi-setup.md) (install onto plain Raspberry Pi OS)
- [Updates](docs/updates.md): over the air, and from a card
- [Security model](docs/security.md)
- [Architecture](docs/architecture.md)
- [Host connection](docs/host-connection.md): USB link, trusted HTTPS, files, clipboard, printing, screen capture, links
- [Sync](docs/sync.md): folders kept the same on a home server or in a cloud, and how it runs
- [Add-ons](docs/addons.md): optional apps such as Navidrome, Kiwix and FreshRSS, how they're kept apart, and how to make and install your own
- [UI standard](docs/ui-standard.md): the Radix-based design language every screen follows

## Layout

```
crates/sidecar-proto    request/response types shared by the web app and the helper
crates/sidecar-helper   privileged helper (Unix socket, NetworkManager, Tailscale)
crates/sidecar-web      web app and dashboard
crates/sidecar-hostlink connection to the host computer (page at /host/, LocalSend receiver)
crates/sidecar-update   over-the-air updates: signature check, install, going back
crates/sidecar-addons   add-on manager (rootless Podman, encrypted folders, firewall)
deploy/addons/          the add-on catalog
deploy/install.sh       installer for a running Pi (over SSH)
deploy/sidecar-configure  per-device configuration, shared by the installer and the image
deploy/image/           recipe for the flashable image (pi-gen stage, first-boot service)
deploy/gadget/          driver-free USB gadget (opt-in)
deploy/update/          release signing key, update builder, card updater, update test
deploy/                 Caddy, Authelia and systemd files used by the installer
```
