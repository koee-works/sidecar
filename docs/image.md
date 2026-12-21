# The Sidecar image

Sidecar ships as a flashable image: Raspberry Pi OS Lite (64-bit, Trixie) with Sidecar,
Caddy, Authelia, Tailscale and USB gadget networking built in. Sidecar's services start with
the system, like any other part of the OS.

## Flash and set up (no SSH needed)

1. Download `sidecar-*-pi4-arm64.img.xz` from the latest
   [release](https://github.com/koee-works/sidecar/releases) on GitHub. (Untested builds
   between releases are in the **Image** workflow's artifacts: Actions → Image → a run →
   `sidecar-image`.)
2. In Raspberry Pi Imager choose **Raspberry Pi 4**, then **Use custom** and pick the file.
   When Imager offers OS customisation, choose **No**. Sidecar's own setup creates the only
   account you need. (If you customise anyway, Sidecar locks that Linux user and turns SSH
   off on the next boot.)
3. Plug the Pi's USB-C port into your computer and wait about two minutes. The first boot
   may restart once.
4. Open **http://10.12.194.1/** and click **Open Sidecar**. Accept the certificate warning.
   You land on **Set up Sidecar**: pick a user name and password. That's the account you sign
   in with from then on. By default the same password unlocks your encrypted notes and
   files; you can choose a separate vault passphrase instead.
5. Save the **recovery key** Sidecar shows next (copy, download or print it). It's the only
   way back to your notes and files if you forget the password or reset the device.

Setup only works from the computer on the USB link, and only until an account exists.

## The green light

Sidecar has no screen, so the Pi's green activity LED shows what it's doing
(`/usr/local/lib/sidecar/sidecar-led`):

| Light | Meaning |
| --- | --- |
| Slow pulse (1 s on, 1 s off) | Starting up. The first boot takes about two minutes and may restart once. |
| Double blink | Ready for setup: open http://10.12.194.1/ on the plugged-in computer. |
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
   - `sidecar-wipe` to erase everything you added: account, notes and files, transfers,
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
the `vX.Y.Z` tag and the GitHub release, and attaches the image, the arm64 binaries and
`SHA256SUMS`. 0.x versions and versions with a `-` suffix are marked pre-release. Don't
create the tag or the release by hand: the workflow refuses a version whose tag already
exists, and a hand-made release gets no image. To retry a failed release, run the workflow
by hand (Actions → Release → Run workflow) with the same version.
