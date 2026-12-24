# Getting started

From a blank card to signing in to Sidecar for the first time. It takes about 20 minutes,
most of it waiting for the card to be written.

> **Prototype.** Sidecar hasn't run on real Raspberry Pi hardware yet. If a step doesn't do what
> this guide says, note what you saw (the light, what the computer showed) and see
> [When something goes wrong](#when-something-goes-wrong).

## What you need

- A **Raspberry Pi 4** (2 GB or more; 8 GB recommended).
- A **microSD card** of 16 GB or more, or a **USB SSD** (see [Booting from an SSD](#booting-from-an-ssd)).
- A **USB-C cable that carries data**. Many phone charging cables only carry power. A cable
  that came with a phone, laptop or external drive is usually fine.
- A **computer** to plug Sidecar into: Windows 10 (version 2004 or later) or Windows 11 first;
  a Mac or a Linux computer works too. You don't need admin rights on it.
- [Raspberry Pi Imager](https://www.raspberrypi.com/software/) 2.0 or newer, on any computer
  with a card reader (only for writing the card).

## 1. Download the image

1. Open Sidecar's [releases page](https://github.com/koee-works/sidecar/releases).
2. Under the newest release, download `sidecar-…-pi4-arm64.img.xz` (about 1 GB). Leave it
   compressed: Imager reads `.xz` files directly.

Optional: check the download against `SHA256SUMS` from the same release. On Windows run
`certutil -hashfile sidecar-…-pi4-arm64.img.xz SHA256` in a terminal; on a Mac or Linux run
`shasum -a 256 sidecar-…-pi4-arm64.img.xz`. The long number must match its line in `SHA256SUMS`.

## 2. Write the card

1. Put the microSD card (or the SSD, in a USB adapter) into your computer and open
   Raspberry Pi Imager.
2. **Device:** choose **Raspberry Pi 4**, then **Next**.
3. **OS:** scroll to the bottom, choose **Use custom**, pick the `.img.xz` file, then **Next**.
4. **Storage:** choose the card. Check the size so you don't pick another drive. Then **Next**.
5. **Customisation:** if Imager offers it, choose **Skip customisation** (older Imager versions
   ask "Would you like to apply OS customisation settings?": choose **No**). Sidecar has no
   Linux login to set up: you create Sidecar's own account in the browser later. If you
   customise anyway, Sidecar locks that Linux user and turns SSH off when it starts.
6. **Write:** choose **Write**, then **I understand, erase and write**. Let Imager finish
   writing and verifying, then choose **Finish** and take the card out.

The card now has a small drive called **bootfs** that any computer can open. It holds the
[USB mode switch](#the-usb-mode-switch) and is where the [reset files](image.md#reset) go.
You don't need to touch it now.

## 3. Plug Sidecar in

1. Put the card in the Pi (the slot is on the underside, opposite the USB ports).
2. Plug the USB-C cable into the Pi's **USB-C port** (the one marked power, next to the two
   small HDMI ports) and into your computer. A Pi 4 takes its power and its data through that
   one port, so your computer powers it. Use a USB-C port on the computer if it has one: they
   give more power.
3. Watch the small **green light** on the Pi, next to the red power light:

| Green light | What's happening |
| :-- | :-- |
| Slow pulse (1 s on, 1 s off) | Starting up. The very first start takes about two minutes and restarts once along the way. |
| Double blink, repeating | Ready to set up. Go on to step 4. |
| Fast, even blink (5 times a second) | The first start failed. See [When something goes wrong](#when-something-goes-wrong). |
| Steady | Already set up. Go to [Sign in](#6-sign-in). |
| Red light flashing | Not enough power. See [When something goes wrong](#when-something-goes-wrong). |

Your computer finds Sidecar as two new things: a **network adapter** (Windows may say "Setting
up a device") and a small read-only drive called **SIDECAR**. Neither needs a driver.

## 4. Open Sidecar

1. Open the **SIDECAR** drive (in File Explorer on Windows, in the Finder on a Mac) and open
   **Start Sidecar.html**. It waits until Sidecar answers on the cable, then opens Sidecar's
   start page in your browser.

   No SIDECAR drive? Some computers don't allow USB drives. Open your browser and go to
   **http://10.12.194.1/** instead. It's the same page.
2. The page says **Sidecar is connected**. Opening it also gives Sidecar the time from your
   computer, because the Pi has no clock battery and doesn't have internet yet.
3. Click **Open Sidecar**.
4. The browser warns that the connection isn't private. That's expected: for now Sidecar makes
   its own security certificate, and your computer doesn't know it yet.
   - **Edge or Chrome:** **Advanced**, then **Continue to sidecar.10.12.194.1.sslip.io (unsafe)**.
   - **Firefox:** **Advanced…**, then **Accept the Risk and Continue**.
   - **Safari:** **Show Details**, then **visit this website**, and confirm.

   The browser asks once for each Sidecar address, so you'll see this once more when you sign in.
   To stop the warnings on a computer you own, see [Trust Sidecar's certificate](#trust-sidecars-certificate).

## 5. Set up your account

You land on **Welcome to Sidecar**.

1. Choose a **user name** (lowercase letters and digits, starting with a letter) and a
   **password** of 12 characters or more, and type the password again. This is the account you
   sign in with from now on.
2. Under **Protect your data**, leave **Use my account password** selected, unless you want a
   separate passphrase for your encrypted notes and files. You'd choose that after signing in.
3. Choose **Create account**.
4. Sidecar shows your **recovery key** once. Copy it, download it or print it, and keep it
   somewhere safe away from Sidecar. It's the only way back to your notes and files if you
   forget your password or reset Sidecar. Tick **I saved my recovery key somewhere safe** to
   go on.

Setup only works from the computer plugged into Sidecar's USB-C port, and only until an account
exists.

## 6. Sign in

1. Choose **Sign in**. If the browser warns about the certificate again (this time for
   `auth.10.12.194.1.sslip.io`), continue the same way as before.
2. Sign in with your user name and password. The dashboard opens.
3. Choose **Unlock** and type your password once more to open the vault, which holds your notes
   and files. The button is on Home, in the sidebar and in the bar along the bottom. The vault
   locks again after 30 minutes without use, when you unplug Sidecar, or when it restarts.

You're in. Next time, plug Sidecar in, wait for the steady green light, and open
**Start Sidecar.html** or http://10.12.194.1/.

## Next steps

- **Get Sidecar online:** on **Network**, join a Wi-Fi network. Sidecar uses its own connection;
  the computer you're plugged into keeps its own. If Wi-Fi is
  off, pick the country you're in there first.
- **Reach your home services:** on **Network**, sign Sidecar in to Tailscale (or another VPN).
- **Install it as an app:** once Sidecar's certificate is trusted, the browser's **Install**
  button gives Sidecar its own window and taskbar icon.
- **Stay up to date:** **Settings → Software update** installs new versions. See [Updates](updates.md).
- **Shut down safely:** **Settings → Power → Shut down**, then unplug when the green light stops.

## Trust Sidecar's certificate

Only on a computer you own. On a borrowed computer, accept the warning instead.

On Windows, with no admin rights needed:

1. On the start page (http://10.12.194.1/), download **the Sidecar certificate**, or open
   `sidecar-ca.crt` on the SIDECAR drive.
2. Choose **Install Certificate**, then **Current User**.
3. Choose **Place all certificates in the following store**, then **Browse…** and **Trusted Root
   Certification Authorities**, and finish. Windows asks you to confirm: choose **Yes**.
4. Restart the browser.

Firefox keeps its own list: **Settings → Privacy & Security → Certificates → View
Certificates → Authorities → Import**, then tick **Trust this CA to identify websites**.

This step goes away once Sidecar uses its own domain with a public certificate.

## The USB mode switch

`sidecar-usb.txt` on the card's **bootfs** drive says how Sidecar shows up on the computer. The
default, `usb=ncm`, needs no driver on Windows 10 (2004 or later), Windows 11, Mac or Linux. To
change it, shut Sidecar down (or unplug it), put the card in a computer, edit the `usb=` line,
save, and put the card back.

| Line | When to use it |
| :-- | :-- |
| `usb=ncm` | Default. |
| `usb=rndis` | Windows shows the Sidecar with a yellow warning icon in Device Manager (older Windows 10). |
| `usb=ecm` | A Mac doesn't see the Sidecar network adapter. Mac and Linux only. |
| `usb=stock` | Raspberry Pi's own USB mode, without the SIDECAR drive. Sidecar restarts once when switching to or from it. |

## Booting from an SSD

An SSD is faster and lasts longer than a microSD card. Write the image to the SSD the same way
as a card and plug the SSD into one of the Pi's blue USB 3 ports, with no card in the slot.

Pi 4 boards from late 2020 onwards try USB after the card slot. If yours doesn't start from the
SSD (no double blink after a few minutes), use a microSD card for now. An older board needs its
bootloader updated once: write **Misc utility images → Bootloader (Pi 4 family) → USB Boot**
with Imager to a spare card, start the Pi from it until the green light blinks steadily, then
switch back.

An SSD draws more power than a laptop port may give the Pi. If the red light flashes, use a
powered USB hub or a USB-C splitter with its own power.

## When something goes wrong

These are the most common first-time problems. The [troubleshooting guide](troubleshooting.md) covers
the rest: startup, sign-in, Wi-Fi, VPNs and recovery. Most of this table is also on the SIDECAR drive
as **Help.html**, which opens without a network.

| What you see | What to try |
| :-- | :-- |
| No lights at all | The cable is in the wrong port or the computer's port gives no power. Use the Pi's USB-C port and another port on the computer. |
| Red light flashing, or Sidecar keeps restarting | Not enough power. Use a USB-C port on the computer, a shorter cable, or power the Pi from its own supply through a powered hub. |
| Green light keeps pulsing after five minutes | On v0.3.0 and v0.4.0 this always happens: write v0.4.1 or later. Otherwise the card may be badly written. Write it again, and let Imager verify it. |
| Green light blinks fast (5 times a second) | The first start failed. Unplug, put the card in a computer, and open `sidecar-problem.txt` on the **bootfs** drive: it says what went wrong. Please report it with that file. |
| No SIDECAR drive and no new network adapter | The cable only carries power. Try another cable. |
| SIDECAR drive, but no network adapter, or an adapter with a yellow warning icon | Shut Sidecar down and set `usb=rndis` in `sidecar-usb.txt` ([the USB mode switch](#the-usb-mode-switch)). On a work computer, USB network adapters may be blocked by policy. |
| http://10.12.194.1/ doesn't load | Pause any VPN on the computer, or allow it to reach local networks. Unplug any other Pi or USB network gadget. |
| **Open Sidecar** says the site can't be reached, but http://10.12.194.1/ works | The computer couldn't look up Sidecar's name. That name uses the public [sslip.io](https://sslip.io) service, so the computer needs internet, and some routers block such answers. In Edge or Chrome, turn on **Settings → Privacy → Use secure DNS** and try again. |
| The certificate warning says the date is wrong | Open http://10.12.194.1/ first (it gives Sidecar your computer's time), wait ten seconds, then **Open Sidecar** again. |
| "Setup only works from the computer plugged into…" | You're on another network. Open Sidecar from the computer on the USB cable. |
| "Already set up", and you don't know the password | Reset the account: see [Reset](image.md#reset). Your notes and files stay; the recovery key opens them again. |

For the technical side of each step (what runs at first boot, how the USB link and the reset
files work), see [image.md](image.md) and [host-connection.md](host-connection.md).
