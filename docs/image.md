# The Sidecar image

Sidecar ships as a flashable image: Raspberry Pi OS Lite (64-bit, Trixie) with Sidecar,
Caddy, Authelia, Tailscale and USB gadget networking built in. Sidecar's services start with
the system, like any other part of the OS.

## Flash and set up (no SSH needed)

Step by step, from writing the card to the first sign-in: [getting-started.md](getting-started.md).
In short: write `sidecar-*-pi4-arm64.img.xz` from the latest
[release](https://github.com/koee-works/sidecar/releases) with Raspberry Pi Imager (**Raspberry
Pi 4**, **Use custom**, skip customisation), plug the Pi's USB-C port into the computer, open
**Start Sidecar.html** on the SIDECAR drive (or http://10.12.194.1/), and create the account.
Untested builds between releases are in the **Image** workflow's artifacts (Actions → Image → a
run → `sidecar-image`).

Setup only works from the computer on the USB link, and only until an account exists.

## USB: driver-free, with a start drive

The image uses Sidecar's own USB gadget (`deploy/gadget`, see
[host-connection.md](host-connection.md#1-the-usb-link)), not Raspberry Pi's stock one: the
stock `rpi-usb-gadget` 1.0 in Raspberry Pi OS needs a Windows driver install, which needs admin
rights. Sidecar's gadget shows an NCM network adapter that Windows 10 (2004+) and 11 drive with
their built-in driver, plus the read-only **SIDECAR** drive with the start page, offline help
and the CA certificate. `rpi-usb-gadget` stays installed: its NetworkManager profiles run `usb0`.

`sidecar-usb.txt` on the boot partition switches modes (`usb=ncm`, `rndis`, `ecm` or `stock`).
`sidecar-boot` reads it on every boot and runs `deploy/gadget/install-gadget.sh`; a switch to or
from `stock` restarts once.

## The clock

A Pi 4 has no clock battery, and a first boot has no internet (no Wi-Fi is known yet), so the
clock starts at the last saved time, often weeks behind. Caddy's certificates would then be
issued "in the past" and look expired. The landing page at http://10.12.194.1/ sends the
browser's time to `POST /api/clock`; the helper (`clock.rs`) moves the clock forward to it and
restarts Caddy, but only while the clock hasn't been set over the network (NTP) and only when it
is at least two minutes behind. It never moves the clock back.

## Boot test

The Image workflow boots every image it builds in an emulated Pi (`deploy/image/boot-test.sh`)
and fails if first boot doesn't finish or the setup page doesn't answer. Releases go through the
same workflow. The USB link, the green light, Wi-Fi and Bluetooth aren't emulated: those still
need a real Pi. It also updates the last release to the new image: see [updates.md](updates.md#testing).

## The green light

Sidecar has no screen, so the Pi's green activity LED shows what it's doing
(`/usr/local/lib/sidecar/sidecar-led`):

| Light | Meaning |
| --- | --- |
| Slow pulse (1 s on, 1 s off) | Starting up. The first boot takes about two minutes and restarts once. |
| Double blink | Ready for setup: open http://10.12.194.1/ on the plugged-in computer. |
| Fast blink (5 times a second) | First boot failed. `sidecar-problem.txt` on the card's **bootfs** drive has the log. |
| Steady | Set up. Sign in to use it. |
| Red flashing | Not enough power (the Pi's firmware does this). Use another port or a powered hub. |

## Reset

With no screen and no button, reset is a file on the card's boot partition, which any
computer can open:

1. Shut Sidecar down (or unplug it), put the card in a computer, and open the drive named
   **bootfs**.
2. Create an empty file named:
   - `sidecar-reset` to remove the account. Your notes and files stay, locked. Set up a new
     account in the browser, then open them with your recovery key and the new password.
   - `sidecar-wipe` to erase everything you added: account, notes and files, add-ons and their data, transfers,
     Tailscale, NetBird and ZeroTier logins, network settings (including the kill switch),
     and saved Wi-Fi and VPN connections.

   A `.txt` ending is fine (Windows adds one without showing it).
3. Put the card back and start Sidecar. The file is deleted and `sidecar-reset-done.txt`
   says what happened. The light double-blinks when setup is ready.

`sidecar-boot.service` does this early in every boot, before Sidecar's services start.

## What happens on first boot

`sidecar-boot.service` runs on every boot (status light, reset file, Linux user lock). Then
`sidecar-firstboot.service` runs once, before Caddy and the Sidecar services:

- generates this device's Authelia secrets (an image never contains secrets),
- writes the Caddy and Authelia configuration (`sidecar-configure`),
- makes the Pi answer Sidecar's hostnames on the USB link,
- turns on the USB controller (`rpi-usb-gadget on`, which can't run in the build chroot) and
  restarts once,
- starts the Sidecar services. Authelia stays off until setup creates the account.

## Installable app on the host

Sidecar's dashboard is an installable web app: the browser's **Install** button gives it a
taskbar icon, its own window, and shortcuts to Notes and Network. Browsers only offer this
on a trusted HTTPS certificate, so it appears once the real domain replaces the prototype's
local certificate. The app caches only its own page shell, never notes or other data.

## Building the image

CI builds it on an arm64 runner (`.github/workflows/image.yml`): by hand, when the image
recipe changes, and for each release.

Locally, on an arm64 Linux machine with Docker:

```sh
cargo build --release
deploy/image/build.sh target/release
```

The recipe is a [pi-gen](https://github.com/RPi-Distro/pi-gen) stage in
`deploy/image/stage-sidecar`, added after the standard Lite stages.

## Releasing

Add the release notes as `docs/releases/vX.Y.Z.md` in a PR and merge it. The **Release**
workflow (`.github/workflows/release.yml`) then builds the image from that commit, creates
the `vX.Y.Z` tag and the GitHub release, and attaches the image, the signed over-the-air update
(see [updates.md](updates.md)), the arm64 binaries and `SHA256SUMS`. 0.x versions and versions with a `-` suffix are marked pre-release. Don't
create the tag or the release by hand: the workflow refuses a version whose tag already
exists, and a hand-made release gets no image. To retry a failed release, run the workflow
by hand (Actions → Release → Run workflow) with the same version.
