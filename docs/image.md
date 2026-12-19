# The Sidecar image

Sidecar ships as a flashable image: Raspberry Pi OS Lite (64-bit, Trixie) with Sidecar,
Caddy, Authelia, Tailscale and USB gadget networking built in. Sidecar's services start with
the system, like any other part of the OS.

## Flash and set up (no SSH needed)

1. Download `sidecar-*.img.xz` from the **Image** workflow's artifacts on GitHub (Actions →
   Image → latest run → `sidecar-image`).
2. In Raspberry Pi Imager choose **Raspberry Pi 4**, then **Use custom** and pick the file.
   In the customisation screen, set a Linux user and password. Wi-Fi and SSH are optional.
3. Plug the Pi's USB-C port into your computer and wait about two minutes. The first boot
   may restart once.
4. Open **http://10.12.194.1/** and click **Open Sidecar**. Accept the certificate warning.
   You land on **Set up Sidecar**: pick a user name and password. That's the account you sign
   in with from then on.

Setup only works from the computer on the USB link, and only until an account exists.

## What happens on first boot

`sidecar-firstboot.service` runs once, before Caddy and the Sidecar services:

- generates this device's Authelia secrets (an image never contains secrets),
- writes the Caddy and Authelia configuration (`sidecar-configure`),
- makes the Pi answer Sidecar's hostnames on the USB link,
- starts the Sidecar services. Authelia stays off until setup creates the account.

## Installable app on the host

Sidecar's dashboard is an installable web app: the browser's **Install** button gives it a
taskbar icon, its own window, and shortcuts to Notes and Network. Browsers only offer this
on a trusted HTTPS certificate, so it appears once the real domain replaces the prototype's
local certificate. The app caches only its own page shell, never notes or other data.

## Building the image

CI builds it on an arm64 runner (`.github/workflows/image.yml`): by hand, on `v*` tags, and
when the image recipe changes. Locally, on an arm64 Linux machine with Docker:

```sh
cargo build --release
deploy/image/build.sh target/release
```

The recipe is a [pi-gen](https://github.com/RPi-Distro/pi-gen) stage in
`deploy/image/stage-sidecar`, added after the standard Lite stages.
