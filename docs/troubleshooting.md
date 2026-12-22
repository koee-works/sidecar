# Troubleshooting

Find what you see, then try the fixes in order. New to Sidecar? Start with
[Getting started](getting-started.md).

> **Prototype.** Sidecar has barely been tried on real Raspberry Pi hardware. These steps come from
> how Sidecar and Raspberry Pi OS are built, not from repairs on a real device, and the times are
> estimates. If something here is wrong, please [report it](#report-a-problem).

| Problem | Go to |
| :-- | :-- |
| No lights, stuck starting, keeps restarting, slow to start | [Starting up](#starting-up) |
| The computer doesn't see Sidecar | [USB connection](#usb-connection) |
| The page won't open, or the browser warns | [Opening the dashboard](#opening-the-dashboard) |
| Can't set up or sign in, forgotten password, locked notes | [Signing in and the vault](#signing-in-and-the-vault) |
| No Wi-Fi, no internet, hotel sign-in pages, VPNs | [Sidecar's internet](#sidecars-internet) |
| The dashboard is out of reach or a change broke it | [Recovery](#recovery) |
| SSH, remote desktop, files, clipboard | [Apps](#apps) |
| Commands and logs, for IT folks | [Logs and commands](#logs-and-commands) |

## Known problems

Check these first. They're limits of the current version, not something you did.

- **v0.3.0 and v0.4.0 never finish their first start.** The green light keeps pulsing slowly and
  the start page never opens. It's a fault in those two images, not your card, cable or computer.
  Waiting, plugging in again or writing the same image again doesn't help. The fix is in
  v0.4.1 and later: from the [releases page](https://github.com/koee-works/sidecar/releases), write
  that image to the card.
- **Wi-Fi is off, Bluetooth pairing fails and the dashboard has no icons** (v0.4.1). The Wi-Fi
  list on **Network** stays empty, the rescue hotspot says "device is not available", and
  **Pair a phone** says "Not Powered". Fixed in v0.4.2. To keep your card as it is, see
  [Repair a v0.4.1 card](#repair-a-v041-card).
- **The computer needs internet to open the dashboard.** Sidecar's name is looked up on the public
  sslip.io service. See [The start page works but Open Sidecar doesn't](#the-start-page-works-but-open-sidecar-doesnt).
- **The dashboard opens over the USB cable only.** Its name always points at the cable's address,
  so it doesn't open over Wi-Fi or Tailscale without a [change on that computer](#open-the-dashboard-without-the-name-lookup).
- **Turning on internet sharing on the computer hides the dashboard.** Sidecar's address changes
  and the name no longer matches. Turn sharing off to get it back.
- **The browser warns about the certificate**, until you
  [trust it](getting-started.md#trust-sidecars-certificate).

The sslip.io, USB-only, sharing and certificate problems go away once Sidecar has its own domain.

## Starting up

Look at the two small lights on the Pi, next to the USB-C port.

| Lights | Meaning | What to do |
| :-- | :-- | :-- |
| Nothing at all | No power | [No lights](#no-lights) |
| Red off, flickering or flashing | Not enough power | [Not enough power](#not-enough-power-or-sidecar-keeps-restarting) |
| Steady red, green never lights | The Pi can't read the card | [Won't start from the card or SSD](#wont-start-from-the-card-or-ssd) |
| Green repeats a counted pattern, such as 4 or 7 short flashes, then a pause | The Pi found a fault before Linux started | [Flash codes](#flash-codes) |
| Green pulses slowly (1 s on, 1 s off) | Starting up | Wait five minutes, then [Stuck starting](#stuck-starting-the-slow-pulse-never-ends) |
| Green blinks fast and evenly, 5 times a second (v0.4.1 and later) | The first start failed | [The first start failed](#the-first-start-failed-the-fast-blink) |
| Green double blink: two quick blinks, a pause, repeating | Ready to set up. It keeps blinking until you create the account. | [Open Sidecar](getting-started.md#4-open-sidecar) |
| Steady green | Ready to sign in | Open http://10.12.194.1/ |
| Green flashes briefly every 3 s | Asleep | Open the dashboard and choose **Wake up** |

### How long it should take

| | Expect about | Look into it after |
| :-- | :-- | :-- |
| Very first start (restarts once by itself) | 2 minutes | 5 minutes |
| Every later start | 1 minute | 3 minutes |
| Restart from **Settings → Power** | 1 minute | 3 minutes |
| Start after changing to or from `usb=stock` (restarts once) | 2 minutes | 5 minutes |

These are slower with an old or slow card. The page can also take up to a minute longer than the
light: without a network connection, the web server first waits for one. Don't unplug Sidecar during its first start: it is
resizing the card and creating its own keys.

### No lights

1. Use the Pi's **USB-C port**, not one of its big USB ports.
2. Try another port on the computer, directly rather than through a hub without its own power.
3. Try another cable.
4. Try a wall charger, ideally the official Raspberry Pi 4 power supply. If the lights come on,
   the computer's port was the problem. If they don't, the Pi may be faulty.

### Not enough power, or Sidecar keeps restarting

A Pi 4 can draw more than some computer ports give, above all with an SSD attached.

1. Use a USB-C port on the computer, and a short cable.
2. Unplug everything else from the Pi, including the SSD if you start from a card.
3. Give the Pi its own power: a powered USB hub or a USB-C splitter that takes a power supply.
4. If it restarts with the red light steady, write the card again. If it still does, try another card.

### Won't start from the card or SSD

1. Unplug Sidecar, take the card out and push it back in until it sits firmly.
2. Put the card in a computer. You should see a drive called **bootfs**. Windows may also offer to
   format a second part of the card: choose **Cancel**, that's Sidecar's Linux part.
3. No **bootfs**? Write the card again with Raspberry Pi Imager and let it verify.
   **Writing the card erases everything on it**, notes and files included. If you've used this
   Sidecar already, read [Before you write the card again](#before-you-write-the-card-again).
4. Check the download against `SHA256SUMS` ([how](getting-started.md#1-download-the-image)), and
   check that the file name says `pi4-arm64`. The image is for a Pi 4.
5. Try another card.

**From an SSD:** take any card out of the slot and use a blue USB 3 port. If it still doesn't
start, the board may need its bootloader updated, or the SSD may need more power: see
[Booting from an SSD](getting-started.md#booting-from-an-ssd).

### Flash codes

Count the green flashes between pauses. Long flashes, if any, come first.

| Long | Short | Meaning | What to do |
| :-- | :-- | :-- | :-- |
| 0 | 3 | General failure to start | Write the card again, then try another card |
| 0 | 4 | A startup file is missing | Write the card again |
| 0 | 7 | The Linux kernel is missing | Write the card again |
| 0 | 8 or 9 | Memory fault | The Pi may be faulty |
| 1 | 2 | The card draws too much current | Try another card |
| 2 | 1, 2 or 3 | The card can't be read | Write the card again, then try another card |
| 3 | 1, 2 or 3 | Fault on the board itself | Update the bootloader ([Booting from an SSD](getting-started.md#booting-from-an-ssd)) |

The full list is in Raspberry Pi's documentation, under
[LED warning flash codes](https://www.raspberrypi.com/documentation/computers/configuration.html#led-warning-flash-codes).

### Stuck starting: the slow pulse never ends

The slow pulse means Linux is running, but Sidecar isn't ready yet.

**Using the v0.3.0 or v0.4.0 image?** Stop here: those two always get stuck on their first start, and
nothing below helps. You need v0.4.1 or later (see [Known problems](#known-problems)). The version is
in the name of the image file you downloaded.

With any other version:

1. Wait five minutes on the very first start, three on later ones.
2. Open http://10.12.194.1/. If **Sidecar is connected** appears, choose **Open Sidecar** and see
   whether it works anyway.
3. Unplug Sidecar, wait ten seconds, and plug it in again.
4. If you had already set up an account, sign-in may be what's failing.
   [Reset the account](#reset-files): your notes and files stay, and your recovery key opens them.
5. If this is a new card, write it again with the newest version.

To see what it's waiting for, connect a screen to the Pi's **HDMI 0** port (the one next to the
USB-C port) with a micro-HDMI cable before you plug Sidecar in. Startup messages appear there. A
`sidecar login:` prompt means Linux started normally; the image has no Linux password, so you
can't sign in at it.

### The first start failed: the fast blink

From v0.4.1, Sidecar blinks fast when its first start fails, and leaves a log on the card.

1. Unplug Sidecar, wait ten seconds, and plug it in again. It retries the first start.
2. If it still blinks fast, put the card in a computer and open `sidecar-problem.txt` on the
   **bootfs** drive. It says what went wrong.
3. [Report it](#report-a-problem) and attach that file.
4. Write the card again. Nothing is lost: you hadn't set up an account yet.

## USB connection

Work through these in order. Each one rules out a layer.

**No SIDECAR drive and no new network adapter**

1. Wait until the green light double-blinks or stays steady.
2. Try another cable. Many charging cables carry only power: the lights come on, but the computer
   sees nothing.
3. Try another port on the computer, without a hub or dock.

**SIDECAR drive, but no network adapter**, or an adapter with a yellow warning icon in Windows
**Device Manager → Network adapters**

1. Unplug Sidecar, wait ten seconds, and plug it in again.
2. Change the USB mode on the card: `usb=rndis` for older Windows 10, `usb=ecm` for a Mac. See
   [The USB mode switch](getting-started.md#the-usb-mode-switch).
3. On Windows, clear what it remembers about the device: in Device Manager choose **View → Show
   hidden devices**, right-click the Sidecar adapter, choose **Uninstall device**, and plug
   Sidecar in again.
4. On a work computer, USB network adapters may be blocked by policy. Sidecar can't get around
   that. Use another computer.

**Network adapter, but no SIDECAR drive**

Many work computers block USB drives. Sidecar works without it: open http://10.12.194.1/. The
drive is also missing in `usb=stock` mode.

**The adapter comes and goes**

That's nearly always power. See
[Not enough power](#not-enough-power-or-sidecar-keeps-restarting).

## Opening the dashboard

### http://10.12.194.1/ doesn't load

1. Type the whole address with `http://`. Some browsers switch to `https://`, which doesn't work
   on this address.
2. Pause any VPN on the computer, or allow it to reach local networks. The same goes for security
   software and a browser proxy.
3. Turn off internet sharing for the Sidecar adapter on the computer (Windows **Internet Connection
   Sharing**, macOS **Internet Sharing**), then unplug Sidecar and plug it in again.
4. Unplug any other Sidecar or Pi. Two of them use the same address.
5. Check the address the computer got. On Windows run `ipconfig`; on a Mac or Linux run
   `ifconfig` or `ip addr`. The Sidecar adapter should have an address that starts with
   `10.12.194.`. If it starts with `169.254.`, Sidecar didn't hand one out: wait a minute, then
   plug it in again. If it stays that way, Sidecar's side of the cable wasn't set up during its
   first start. Please [report it](#report-a-problem), with the version.

### The start page works but Open Sidecar doesn't

The computer couldn't look up `sidecar.10.12.194.1.sslip.io`.

1. Check that the computer has internet.
2. Some routers and company networks block names that point at private addresses. In Edge or
   Chrome, turn on **Settings → Privacy → Use secure DNS** and try again, or switch the computer
   to another network, such as a phone hotspot.
3. On a computer you manage, you can [skip the lookup](#open-the-dashboard-without-the-name-lookup).

### Certificate warnings

- **"Not private" or "not trusted":** expected for now. Continue past it, or on your own computer
  [trust the certificate](getting-started.md#trust-sidecars-certificate). You'll see it once for
  `sidecar.…` and once for `auth.…`.
- **The date is wrong, or the certificate has expired:** the Pi has no clock battery. Open
  http://10.12.194.1/, which gives Sidecar the computer's time, wait ten seconds, and try again.
  Check that the computer's own date is right too. Sidecar only moves its clock forward, so if its
  clock is ahead, give it internet and it corrects itself.
- **It came back after you wrote the card again:** a fresh Sidecar makes a new certificate. Remove
  the old one from the computer and trust the new one.

### "Sidecar disconnected"

The page hides itself when Sidecar doesn't answer for five seconds. Check the cable and the light.
The page comes back by itself once Sidecar answers. If it happens again and again, suspect
[power](#not-enough-power-or-sidecar-keeps-restarting).

### Pages open, but cards show errors

| Message | What to try |
| :-- | :-- |
| "Could not reach the helper" or "The helper did not answer in time" | Wait a minute, then restart from **Settings → Power**. If that fails too, unplug Sidecar and plug it in again. |
| "NetworkManager is not available" | The same |
| "Something went wrong on the Sidecar" | Try again, then restart. If it stays, [report it](#report-a-problem). |

## Signing in and the vault

| What you see | What to do |
| :-- | :-- |
| "Plug in to set up", or setup "only works from the computer" on the USB port | Open Sidecar from the computer on the USB cable. Setup is refused from anywhere else. |
| "Already set up", and you know the password | Choose **Sign in**. If you land on "Already set up" again, sign-in isn't running: wait a minute, then [Stuck starting](#stuck-starting-the-slow-pulse-never-ends). |
| "Already set up", and you don't know the password | [Reset the account](#reset-files) |
| The right password is refused | Check Caps Lock and the keyboard layout. After 5 wrong tries in 2 minutes, sign-in is blocked for 10 minutes, even with the right password. Wait it out. |
| The sign-in page keeps coming back | Allow cookies for the site, or leave private browsing. Always open Sidecar from http://10.12.194.1/. Then check the [date](#certificate-warnings). |
| Signed out after a while | Normal: after 1 hour without use, or 12 hours at most |
| Signed out and locked after unplugging or restarting | Normal: Sidecar locks when the cable is pulled |

### Notes and files won't unlock

- The vault locks after 30 minutes without use, when you unplug, and on every restart.
- It opens with your account password, unless you chose a separate vault passphrase at setup.
- **"Too many wrong tries":** wait five minutes.
- **Forgot it?** Choose **Forgot it? Use your recovery key** on the unlock screen. The key is 32
  letters and digits in 8 groups of 4; capitals and dashes don't matter.
- **After an account reset**, the vault still has its old password. Open it with the recovery key
  and your new password.

**If you've lost both the password and the recovery key, the notes and files can't be opened by
anyone.** That's what the encryption is for. The only way on is to
[wipe Sidecar](#reset-files) and start again.

Can still open the vault, but lost the key? Make a new one now: **Settings → Vault → Make a new
recovery key**. The old key stops working.

## Sidecar's internet

Sidecar has its own connection, separate from the computer's. The computer's internet working
says nothing about Sidecar's, and the other way round. **Network** shows what Sidecar is using.

### Wi-Fi

| What you see | What to do |
| :-- | :-- |
| "Wi-Fi is off" | Pick the country you're in and choose **Turn on Wi-Fi**. Wi-Fi rules differ by country, so it stays off until you do. |
| "No networks in range" | On v0.4.1 this is a [known problem](#known-problems). Otherwise choose **Scan again** and move closer to the router. |
| Your network isn't listed | Hidden networks aren't supported yet. The Pi 4 also can't see Wi-Fi 6E (6 GHz) networks: turn on 2.4 or 5 GHz. |
| "Wrong password, or the network refused the Pi" | Type the password again. If it's right, check whether the router blocks new devices. |
| "Timed out after 30 seconds" | Weak signal or a busy network. Move closer and try again. |
| Work or school Wi-Fi that wants a user name | Not supported yet. Use a phone hotspot or Ethernet. |
| Joined, then went back to the old network | See [A change undid itself](#a-change-undid-itself) |
| Connected, but "No internet" | Choose **Reconnect**. If other devices on that Wi-Fi have no internet either, it's the router. |

### Hotel and cafe sign-in pages

1. Join the network. Within a minute, **Network** says it wants you to sign in.
2. Choose **Open sign-in page** and finish in the new tab. Sidecar notices within a few seconds.
3. No new tab? The browser blocked the pop-up: allow it for Sidecar and try again.
4. The page stays blank or its buttons do nothing? Some sign-in pages don't work through Sidecar.
   Use a phone hotspot instead.

It closes by itself after 10 minutes. Open it again if you need longer.

### VPNs

| What you see | What to do |
| :-- | :-- |
| "No internet: the kill switch is on" | Your VPN dropped and Sidecar is blocking traffic so nothing leaks. Wait for the VPN to come back, or turn that VPN off on **Network**. |
| Tailscale: "Needs sign-in" | Choose **Connect** and open the sign-in link |
| Tailscale or ZeroTier: waiting for approval | Approve this device in that service's admin page |
| "Tailscale isn't running" | Restart Sidecar. If you installed Sidecar yourself, check that Tailscale is installed. |
| A WireGuard or OpenVPN file is refused | The message names the line. Sidecar refuses files that run commands (`PostUp`, `up`, `script-security`), and OpenVPN files whose certificates are in separate files. Ask your provider for one file with everything inside. |
| VPN is on, but home devices don't answer | Check that the device is on, and that it or your home router shares its network with the VPN. Try its VPN address instead of its name. |
| The VPN connects, then goes back off | See [A change undid itself](#a-change-undid-itself) |

### A change undid itself

Sidecar keeps a risky network change only if your browser can still reach it within 60 seconds.
Otherwise it puts the old settings back, so a bad change can't lock you out. Keep the page open
until it says the change is done. If the change keeps coming undone, it really does cut off the
dashboard: a VPN that uses the same addresses as the cable (`10.12.194.0/28`) will do that.

## Recovery

From the least to the most drastic. Stop at the first one that works.

1. **Undo the network change:** wait 60 seconds, or choose **Undo now** on **Network**.
2. **Restart:** **Settings → Power → Restart**. If you can't reach it, unplug Sidecar, wait ten
   seconds, and plug it in again. Use **Shut down** when you can: pulling the power while Sidecar
   is saving can lose the latest change or damage the card.
3. **Fix it from a phone:** see [Phone rescue](#phone-rescue).
4. **Reset the account** with a file on the card. Notes and files stay.
5. **Wipe Sidecar** with a file on the card. Everything you added is erased.
6. **Write the card again.** Everything on the card is erased.

### Phone rescue

For when Sidecar's own internet is broken. It can refresh the network, undo a change, join Wi-Fi,
restart or shut down. It can't open your notes or files.

- **Android, over Bluetooth:** pair the phone beforehand in **Settings → Phone rescue**. Then open
  the [Sidecar remote](https://koee-works.github.io/sidecar/remote/) in Chrome and connect.
- **Any phone, over the rescue hotspot:** join the Wi-Fi network **Sidecar-rescue-XXXX** and open
  http://10.42.99.1. It starts by itself after 2 minutes without internet. The password is in
  **Settings → Phone rescue**, so **write it down before you need it**.

| What you see | What to do |
| :-- | :-- |
| No hotspot appears | Pick your Wi-Fi country on **Network** first. On v0.4.1 this is a [known problem](#known-problems). Otherwise wait three minutes. It starts once per outage and stops after 10 minutes unused: restart Sidecar to get it again. If a hotel sign-in page is waiting, it holds off for longer. |
| Phone says the hotspot has no internet | Expected. Stay connected and open http://10.42.99.1. |
| "Bluetooth isn't available here" | Use Chrome on Android. iPhones can't do this: use the hotspot. |
| "Bluetooth couldn't switch on" | Try again in a moment, then restart Sidecar |
| The phone can't find Sidecar | Only a paired phone can connect. Turn on the phone's Bluetooth and stand close. |
| "The phone didn't share its internet" | Turn on Bluetooth tethering on the phone first |

### Reset files

Sidecar has no reset button. You put an empty file on the card instead.

1. Shut Sidecar down, or unplug it. Put the card in a computer and open the drive called **bootfs**.
2. Create an empty file there, not inside a folder:

   | File name | Removes | Keeps |
   | :-- | :-- | :-- |
   | `sidecar-reset` | The account | Notes, files, Wi-Fi and VPNs. The vault needs your recovery key (or its old password). |
   | `sidecar-wipe` | Account, notes, files, saved Wi-Fi, VPNs and network settings | Only the Sidecar software |

   **`sidecar-wipe` can't be undone.** A `.txt` ending is fine.
3. Eject the card, put it back, and start Sidecar.
4. Wait for the double blink, open http://10.12.194.1/ and set up again.

To check that it worked, look for `sidecar-reset-done.txt` on **bootfs**. If your file is still
there and that one isn't, Sidecar didn't get far enough to read it: see
[Won't start from the card or SSD](#wont-start-from-the-card-or-ssd).

### An update didn't work

Sidecar goes back to the version it had by itself. That can take ten minutes and two restarts, so
leave it plugged in. **Settings → Software update** then says what was wrong, and
`sidecar-update-problem.txt` on the card's **bootfs** drive has the log. You can press **Install**
again, or wait for the next version.

- **"Couldn't reach GitHub":** updates use Sidecar's own internet connection, not the computer's.
  Join a Wi-Fi network on **Network** first.
- **No Software update in Settings:** v0.5.0 and earlier don't have it. Put a newer version on the
  card once: see [updates.md](updates.md#from-a-computer-without-internet-on-the-sidecar).

### Before you write the card again

Writing the card erases your notes and files, and Sidecar has no backup feature yet.

- **Sidecar still starts:** copy your files off first, from **Files**, and your notes too.
- **It doesn't start, but the card is readable:** make a full copy of the card with a disk imaging
  tool, or put it aside and write a new one. The copy is still encrypted, so keep your recovery key.
- **You only want a newer version:** don't write the card. [Update it](updates.md) instead.
- **You only want to start fresh:** `sidecar-wipe` is quicker than writing the card.

## Apps

| What you see | What to do |
| :-- | :-- |
| Remote: "Couldn't reach …" | Check the address and that the computer is on. For a computer at home, Sidecar's VPN must be connected. |
| Remote: the server's key has changed | Sidecar refuses on purpose: the server was reinstalled, or something is pretending to be it. If you know why it changed, remove the old key under **Trusted servers** and connect again. |
| Remote: "didn't accept the Sidecar's key" | Copy the public key from **Remote → SSH keys** into `~/.ssh/authorized_keys` on that computer |
| Remote desktop "isn't running" | Restart Sidecar. SSH works without it. |
| Windows remote desktop refuses | Windows Home can't be connected to. On Pro, turn on **Settings → System → Remote Desktop**. |
| A session ended with "The vault locked" | Unlock the vault and connect again |
| Files: can't open a folder on this computer | Only Chrome and Edge can. In Firefox and Safari, pick the files instead. |
| Files: an upload is refused | Sidecar keeps 1 GB free. Delete something first. |
| Files: a USB drive isn't listed | It must be in one of the Pi's own USB ports, not the computer's. Wait a few seconds, then try another port. A drive that isn't formatted isn't listed. |
| Files: a USB drive is listed but can't be opened | Encrypted drives and Mac formats (APFS, HFS+) don't work. FAT, exFAT, NTFS and ext4 do. |
| Files: a USB drive is read-only | It's write-protected, or Windows didn't shut it down fully. Plug it into Windows, eject it there, and try again. |
| Files: a drive won't eject | Something is still being copied to it. Wait for that, then eject again. |
| Sidecar restarts when a USB drive is plugged in | The drive draws too much power. Use one with its own power supply, or a powered USB hub. |
| Clipboard or screen capture is missing | They need a [trusted certificate](getting-started.md#trust-sidecars-certificate), and some work computers block them |

## Logs and commands

These need a Linux command line. The flashed image has none on purpose: its Linux account is
locked and SSH is off. If you [installed Sidecar yourself](pi-setup.md), use
`ssh <your-user>@10.12.194.1` or the Pi's address on your network.

### Is everything running?

```sh
systemctl --failed
systemctl status sidecar-boot sidecar-gadget sidecar-helper sidecar-web authelia caddy
```

| Service | If it's down |
| :-- | :-- |
| `sidecar-gadget` | No USB adapter or SIDECAR drive (not used in `stock` mode) |
| `caddy` | No page opens at all |
| `authelia` | "Already set up" instead of the sign-in page. Off until an account exists. |
| `sidecar-web` | The dashboard fails and the light pulses slowly |
| `sidecar-helper` | The network and power cards show errors |
| `guacd` | No remote desktop; SSH sessions still work |

### Read the logs

```sh
journalctl -b -u sidecar-web -u sidecar-helper -u authelia -u caddy --no-pager | tail -n 200
journalctl -b -u sidecar-boot -u sidecar-firstboot -u sidecar-gadget --no-pager
```

Raspberry Pi OS keeps logs in memory, so they're gone after a restart. To keep them:

```sh
sudo mkdir -p /etc/systemd/journald.conf.d
printf '[Journal]\nStorage=persistent\nSystemMaxUse=200M\n' | sudo tee /etc/systemd/journald.conf.d/99-persistent.conf
sudo systemctl restart systemd-journald && sudo journalctl --flush
```

### Common checks

| Check | Command |
| :-- | :-- |
| Power: `throttled=0x0` is good | `vcgencmd get_throttled` |
| What makes startup slow | `systemd-analyze blame` and `systemd-analyze critical-chain` |
| Clock | `timedatectl` |
| Disk space | `df -h /` |
| USB link | `sudo sidecar-gadget status` and `ip addr show usb0` |
| Network | `nmcli device` and `nmcli radio` |
| Wi-Fi or Bluetooth blocked | `rfkill list` and `journalctl -u sidecar-radio` |
| Firewall and kill switch | `sudo nft list table inet sidecar` |
| Tailscale | `tailscale status` |

### Logs from a flashed image

You need a Linux computer with a card reader. The card's second partition is **rootfs**.

1. Mount **rootfs** and create `etc/systemd/journald.conf.d/99-persistent.conf` in it, with the
   three `[Journal]` lines above.
2. Put the card back, start Sidecar, wait until the problem has happened, and unplug it.
3. Mount **rootfs** again and read the logs, with your own mount path:
   `sudo journalctl -D /media/you/rootfs/var/log/journal`

### Repair a v0.4.1 card

Turns on Wi-Fi and Bluetooth and brings the icons back. Your account, notes and files stay. You
need a Linux computer with a card reader.

1. Shut Sidecar down from **Settings → Power**, and put its card in the computer.
2. Open both of the card's drives, **bootfs** and **rootfs**, in the file manager.
3. Download [repair-card.sh](../deploy/image/repair-card.sh) and run it with your own two-letter
   country code: `sudo bash repair-card.sh US`
4. Eject both drives, put the card back, and start Sidecar.

### Turn Wi-Fi on by hand

You only need this if the **Network** page can't do it. The Wi-Fi radio must follow your country's rules, so Raspberry Pi OS keeps it off until a country
is set. Use your own two-letter country code in place of `US`.

If you have a command line:

```sh
sudo raspi-config nonint do_wifi_country US
sudo nmcli radio wifi on
```

On a flashed image, use the [card repair script](#repair-a-v041-card).

### Open the dashboard without the name lookup

On a computer where you're an administrator, add one line to the hosts file
(`C:\Windows\System32\drivers\etc\hosts`, or `/etc/hosts` on a Mac or Linux):

```
10.12.194.1  sidecar.10.12.194.1.sslip.io auth.10.12.194.1.sslip.io
```

That works over the USB cable without internet. To reach the dashboard over Tailscale instead, put
Sidecar's Tailscale address (`100.…`) at the start of the line. Over Wi-Fi, use its Wi-Fi address
and turn on **Also open the dashboard on Wi-Fi and other networks** under **Network**.

## Report a problem

[Open an issue](https://github.com/koee-works/sidecar/issues/new) with:

- the Sidecar version (at the bottom of **Help.html** on the SIDECAR drive, or the image's file name),
- the Pi model, and whether it starts from a card or an SSD,
- the computer, its operating system and the browser,
- what the lights did, and how long you waited,
- the exact message, or a photo of the screen,
- `sidecar-problem.txt` from the card's **bootfs** drive, if it's there,
- what you already tried from this page.

**Never post** your password, recovery key, rescue hotspot password or VPN files. Logs can contain
Wi-Fi names, addresses and your user name: read them through before you post them.
