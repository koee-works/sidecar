# Set up the Pi 4 and test from Windows

This gets the first prototype running: a Pi 4 that shows up on a Windows computer as a USB
network adapter and serves a signed-in dashboard listing nearby Wi-Fi networks and
Tailscale status.

> **Easier route:** flash the ready-made Sidecar image and set it up in the browser, with no
> SSH. See [image.md](image.md). The steps below install Sidecar onto a plain Raspberry Pi OS.

You need: a Pi 4, an SSD or microSD card, the official Pi power supply for setup, a USB-C
data cable, a Windows 10/11 computer, and about 30 minutes (most of it is the first build).

## 1. Flash the OS

1. Open [Raspberry Pi Imager](https://www.raspberrypi.com/software/) (version 2.0 or newer).
2. Choose **Raspberry Pi 4**, then **Raspberry Pi OS Lite (64-bit)**. It must be the
   Trixie-based release, because the USB gadget package needs it.
3. Choose the SSD (in a USB adapter) or the microSD card. If the Pi won't boot from the SSD,
   use the microSD card for now.
4. In the customisation screen set:
   - hostname `sidecar`
   - your user name and password
   - your home Wi-Fi
   - **Enable SSH** (password is fine for now)
5. Write the card, put it in the Pi, and power it from the **official power supply** for setup.

## 2. Install Sidecar on the Pi

From any computer on your home network:

```sh
ssh <your-user>@sidecar.local
sudo apt update && sudo apt full-upgrade -y && sudo apt install -y git
git clone https://github.com/koee-works/sidecar.git
cd sidecar
sudo ./deploy/install.sh --with-tailscale
```

The installer asks you to choose a Sidecar password (12 characters or more). That is the
password for the dashboard, separate from your Linux password.

Then sign the Pi into your Tailscale account and reboot:

```sh
sudo tailscale up      # open the link it prints and approve the device
sudo reboot
```

To install a newer version later: `cd ~/sidecar && git pull && sudo ./deploy/install.sh`.

## 3. Plug it into Windows

1. Unplug the power supply. Plug a USB-C cable from the Pi's **USB-C port** into the Windows
   computer. On a Pi 4 that port is both power and data, so the computer powers the Pi.
2. Wait about a minute for it to boot.
3. Open **Device Manager → Network adapters**. Look for a new adapter (something like
   "Remote NDIS" or "USB Ethernet").
4. In the browser, open **http://10.12.194.1/**. You should see "Sidecar is connected".
5. Click **Open Sidecar**. The browser warns about the certificate (expected, see below).
   Continue, sign in with the user and password from step 2, and the dashboard appears.

## 4. What to report back

These answers decide the next steps.

1. **Driver:** Did Windows show the adapter on its own, or did it need a driver? If the
   adapter has a yellow warning icon, note its name. The `rpi-usb-gadget` project offers a
   Windows driver, but installing it needs admin rights, which is the problem Sidecar is
   meant to avoid.
2. **Power:** On the Pi (over SSH via Tailscale, or `ssh <user>@10.12.194.1`), run
   `vcgencmd get_throttled`. `throttled=0x0` is good. Anything else means the computer's
   port can't power the Pi well. Tell me which computer and port you used.
3. **Names:** Did `https://sidecar.10.12.194.1.sslip.io/` open?
4. **Wi-Fi and Tailscale:** Did both cards on the dashboard fill in?
5. **Memory:** Run this on the Pi and paste the output:
   ```sh
   free -m
   systemctl show -p MemoryCurrent caddy authelia sidecar-web sidecar-helper tailscaled
   ```

## Known limits of this prototype

- **Certificate warning.** Caddy uses its own local certificate authority until we buy the
  domain. The landing page has a link to download that certificate and steps to trust it
  for your Windows user only (no admin rights). Only do that on a computer you control.
- **Temporary hostnames.** The dashboard lives at `sidecar.10.12.194.1.sslip.io`.
  [sslip.io](https://sslip.io) is a public DNS service that answers with the IP in the name.
  The Pi also answers these names itself on the USB link, so they should work even when the
  computer is offline. If they don't, tell me: the fix is the real domain.
- **Fixed address.** `10.12.194.1` is the Pi's address when it shares its own connection.
  If Windows "Internet Connection Sharing" is turned on for the Pi's adapter, the Pi takes
  an address from Windows instead (usually `192.168.137.x`), and the names above won't
  point at it. Leave sharing off for this test.
- **Password only.** Sign-in is one factor for now. Passkeys and TOTP are already enabled in
  Authelia; switching the rule to `two_factor` comes once one is enrolled.
- **No clock battery.** The Pi 4 has no real-time clock. If it boots without internet its
  clock can be wrong, which can break sign-in until it syncs.

## Troubleshooting

More problems and fixes, with the commands to check them: [troubleshooting.md](troubleshooting.md).

| Symptom | Check |
| :-- | :-- |
| `http://10.12.194.1/` doesn't load | Is the cable a data cable? Is it in the Pi's USB-C port? On the Pi: `ip addr show usb0` |
| Sign-in page loops back to itself | Is the Pi's clock right (`date`)? Look at `journalctl -u authelia -n 50` |
| Dashboard cards show an error | `journalctl -u sidecar-helper -n 50` and `journalctl -u sidecar-web -n 50` |
| Tailscale card says "isn't running" | `sudo systemctl status tailscaled`, then `sudo tailscale up` |
| Pi reboots or the adapter drops | Power. Try another USB-C port, ideally one with USB Power Delivery |
