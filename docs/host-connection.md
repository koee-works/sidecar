# Host connection

How Sidecar connects to the computer it is plugged into, and what it can do with that
computer. The rule: the host is a peripheral that installs nothing. Everything goes through
the USB network link and the host's own browser, and the host user approves each action.

"No required install" is not "leaves no trace": the browser keeps history and downloads, and
Windows remembers the USB adapter.

```
 Host computer                                   Sidecar (Pi 4)
 ┌────────────────────────────┐  USB-C   ┌──────────────────────────────────────────┐
 │ OS driver (built in)       │◀────────▶│ USB gadget: usb0 (NCM, RNDIS or ECM)      │
 │ browser ── https ──────────┼──────────┼▶ Caddy ─ Authelia ─ sidecar-web           │
 │   /host/ page              │          │                      └ sidecar-hostlink   │
 │   ├ file picker, drag/drop │  upload  │                         ├ transfer area   │
 │   ├ downloads              │◀─────────│                         ├ clipboard shelf │
 │   ├ clipboard API          │          │                         ├ link queue ─SSE─┼─▶ page
 │   ├ getDisplayMedia        │  upload  │                         └ USB link status │
 │   └ print dialog           │          │                                           │
 └────────────────────────────┘          └──────────────────────────────────────────┘
```

Who owns what: this document covers the USB function, trusted HTTPS, and host interactions.
Addresses, shared vs client mode, the stable hostname and DNS belong to the networking layer
(`sidecar-net` and the helper's `network_status` action).

## 1. The USB link

### Stock gadget vs Sidecar gadget

| | Stock (`rpi-usb-gadget` 1.0) | Sidecar gadget (image default; `--gadget sidecar` for install.sh) |
| :-- | :-- | :-- |
| How | `g_ether` kernel module | configfs, `deploy/gadget/sidecar-gadget.sh` |
| Windows 10/11 | RNDIS; needs Raspberry Pi's driver (admin) | NCM with Microsoft OS descriptor `WINNCM`: Windows loads its built-in UsbNcm driver |
| macOS | CDC-ECM, built in | NCM (expected to work, to verify); set `SIDECAR_GADGET_FUNCTION=ecm` if not |
| Linux | CDC-ECM, built in | NCM, built in |
| Interface on the Pi | `usb0` | `usb0`, so the stock NetworkManager profiles and ICS watcher are unchanged |

The stock gadget needing a driver on Windows contradicts "nothing to install", which is why
the Sidecar gadget exists, and why the flashed image uses it. (`rpi-usb-gadget` 1.1, in Raspberry
Pi's git repository since November 2026 but not yet in Raspberry Pi OS as of December 2026,
switches to a configfs RNDIS + ECM gadget with Microsoft OS descriptors, bridged as `usb0`.
Sidecar's gadget handles it: `install-gadget.sh` masks `rpi-usb-gadget.service`, the script
releases the controller from any other gadget, and its interface becomes `usbecm0`, the
bridge port that 1.1's NetworkManager profiles expect.) Raspberry Pi's own docs say Windows "has no built-in driver" for
their gadget; that is true of `g_ether`'s RNDIS, not of USB networking in general. Windows
picks drivers for composite devices from Microsoft OS descriptors, and Windows 10 (2004 and
later) and Windows 11 ship a class driver for NCM.

Functions (`/etc/sidecar/gadget.env`, `SIDECAR_GADGET_FUNCTION`):

- `ncm` (default): Windows 10 2004+ and 11, Linux, macOS (verify).
- `rndis`: fallback for Windows; uses the inbox RNDIS driver through compatible ID
  `RNDIS` / `5162001`. Microsoft is phasing RNDIS out, so this is a fallback only.
- `ecm`: macOS and Linux only.

Windows caches what it learned about a device per vendor ID, product ID and `bcdDevice`, so
each function has its own `bcdDevice` (ncm 0x0101, rndis 0x0102, ecm 0x0103). After other
changes to the descriptors, remove the device in Device Manager ("Show hidden devices").

On the flashed image, `sidecar-usb.txt` on the boot partition picks the function (or `stock`)
without SSH; see [getting-started.md](getting-started.md#the-usb-mode-switch).

The gadget uses the Linux Foundation's composite-gadget IDs (`1d6b:0104`). A product needs its
own USB vendor and product IDs.

Install or switch back:

```sh
sudo ./deploy/install.sh --gadget sidecar   # driver-free gadget, then reboot
sudo ./deploy/install.sh --gadget stock     # back to rpi-usb-gadget's g_ether, then reboot
sudo sidecar-gadget status
```

### The SIDECAR drive

With the Sidecar gadget, the host also sees a small read-only USB drive called **SIDECAR**.
Every OS mounts it with its own driver, and it works even when networking doesn't.

| File | Purpose |
| :-- | :-- |
| `Start Sidecar.html` | Waits until Sidecar answers on the cable, then opens its landing page |
| `Help.html` | The connection troubleshooting table, readable offline |
| `sidecar-ca.crt` | Sidecar's local CA certificate, while the prototype uses one |
| `README.txt` | What the drive is |

- `deploy/gadget/build-drive.sh` builds the 2 MiB FAT image from `deploy/gadget/drive/`. It
  takes addresses from `/etc/sidecar/host.env`, which `sidecar-configure` writes.
- `sidecar-gadget-drive.path` rebuilds the image when Caddy's CA certificate appears or the
  addresses change, then swaps it in with `sidecar-gadget refresh-drive`. The host sees the
  disk ejected and put back; the network stays up.
- The start page is a `file://` page, so it can't read normal answers from Sidecar. Caddy
  answers `http://10.12.194.1/sidecar-ping` with `Access-Control-Allow-Origin: *` so the page
  can tell when Sidecar is up. `SIDECAR_DRIVE_ADDRESSES` adds more addresses to try, such as
  the fixed address the networking layer uses in client mode.
- `SIDECAR_GADGET_DRIVE=0` in `/etc/sidecar/gadget.env` turns the drive off.
- A failed drive build never stops the network part of the gadget.

Limits: managed computers often block USB storage (then the drive just doesn't appear). macOS
may warn "Disk Not Ejected Properly" when Sidecar is unplugged. The stock `g_ether` gadget can't
show a drive, so this needs Sidecar's gadget (the image default, or `--gadget sidecar`).

### Lock on unplug

When a host that was connected goes away for 2 seconds, Sidecar:

1. clears the clipboard shelf and any links waiting to open,
2. switches the LocalSend receiver off,
3. locks the vault,
4. signs every browser out (the helper's `end_sign_in_sessions` action restarts Authelia,
   whose sessions live in memory).

In the host's browser, the `/host/` page hides its content after 5 seconds without contact,
and reloads to the sign-in page when Sidecar comes back.

"Goes away" is any link state other than `connected` once one was seen. That includes the
host suspending the bus when it sleeps, which should lock too. Short blips under 2 seconds are
ignored. It's on by default; `SIDECAR_LOCK_ON_UNPLUG=0` turns it off.

Worth knowing:

- If the host powers the Pi, unplugging also turns the Pi off. That already wipes the vault key
  and every session, because both live only in memory. This feature is for a Pi that keeps its
  own power (battery, powered hub, Y-cable).
- Signing out restarts Authelia, so it also signs out sessions on other devices, such as a
  phone on the tailnet.
- The Pi 4's USB-C port may not report a cable pull directly, because that port's power line
  isn't wired for sensing. The host stopping the bus should still show up as `suspended` or
  `not attached`. This needs checking on hardware.

### Link status

The `/host/` page and `GET /api/host/status` report what the Pi can see, without privileges:

| State | Meaning | Source |
| :-- | :-- | :-- |
| `no_gadget` | gadget mode isn't enabled | no entry in `/sys/class/udc` |
| `unplugged` | no host, or a power-only cable | UDC state `not attached` |
| `no_driver` | host sees the device, no driver bound (Windows: yellow warning icon) | UDC state `default` or `addressed` |
| `link_down` | driver bound, interface down | UDC `configured`, no carrier |
| `connected` | working | UDC `configured`, carrier on `usb0` |

In shared mode it also names the host computer, from NetworkManager's dnsmasq lease file.

### Limits no software here can fix

- **Hosts that block USB network adapters.** Device-installation policies and endpoint
  security tools on managed computers can refuse new USB network devices. There is nothing to
  do from the Pi's side. Fallback: reach Sidecar over Wi-Fi or Tailscale from that computer,
  or don't use that computer.
- **Host VPNs** can grab all traffic, including to the USB subnet, or refuse local networks.
- **Power.** A Pi 4 can draw more than a laptop port supplies (the USB 2 descriptor says
  500 mA; a Pi 4 with an SSD can need well over 1 A). Brown-outs show as the adapter dropping.
  Check `vcgencmd get_throttled`.
- **Only one Sidecar per host** in shared mode, because both would use `10.12.194.1`.

## 2. Trusted HTTPS (secure context)

Browsers only offer the clipboard API, screen capture and folder access to pages in a
secure context: HTTPS with a certificate the browser trusts, or `localhost`. A page on
`http://10.12.194.1` gets none of them, and a page with a certificate warning clicked through
is not reliably treated as secure.

| Stage | Certificate | Host side |
| :-- | :-- | :-- |
| Now (prototype) | Caddy's local CA | Import the CA for the current user (no admin on Windows). Only on computers you own |
| Next (domain bought) | Let's Encrypt via DNS-01 on the Pi, `deploy/caddy/tls-dns01.caddy.tmpl` | Nothing |
| Product | A broker service that does DNS-01 for each device's own hostname, so no Pi holds a DNS API token | Nothing |

DNS-01 is needed because Let's Encrypt can't reach a Pi on a private USB address. The A record
pointing the hostname at the Pi's current address is the networking layer's job. Some home
routers drop public DNS answers that point at private addresses (DNS rebinding protection);
Sidecar's own DNS on the USB link avoids that in shared mode.

Recommended DNS host for the prototype domain: Cloudflare (free, API tokens can be limited to
DNS edits on one zone, and `caddy-dns/cloudflare` is maintained).

## 3. Host interactions

All of these live at `https://sidecar.<domain>/host/` behind sign-in, in the
`sidecar-hostlink` crate.

| Interaction | How it works | Needs | Limits |
| :-- | :-- | :-- | :-- |
| Files from host | File picker, folder picker, drag and drop or paste; streamed `PUT /api/host/files/{name}` | Any browser; folder picker in Chromium, Firefox and Safari | Flat folder; folder paths become `a - b - c.txt` names. Default caps 4 GB per file, 16 GB total |
| Files to host | Ordinary download | Any browser | Lands in the host's Downloads; the host's antivirus may scan or block |
| Clipboard to Sidecar | "Paste from this computer" (`navigator.clipboard.readText`), or Ctrl+V into the box | Secure context; the browser asks or shows a paste prompt | Text only. Images pasted on the page upload as files |
| Clipboard to host | "Copy" (`navigator.clipboard.writeText`) | Secure context, a click | Falls back to selecting the text for Ctrl+C |
| Printing | Opens the file in a print view and calls the browser's print dialog; PDFs open in the browser's viewer | Any browser | Uses the host's printers, so nothing to set up on the Pi. PDF, images and text only |
| Screen capture | `getDisplayMedia`, one frame to PNG; or `MediaRecorder` to WebM/MP4. Saved to the transfer area | Secure context, desktop browser | The browser asks every time. Managed computers can block screen capture by policy |
| Open link on host | Sidecar queues a link (`HostLink::shelf.open_link` in Rust, or `POST /api/host/links`); open pages get it over server-sent events and show it with Open/Dismiss | Any browser | Opens only on a click: no popup-blocker fights, and the user sees the host name first. Only http(s) without embedded credentials |

### Security choices

- Every route sits behind Authelia and `sidecar-web`'s `require_user`; writes also need a
  same-origin request (`same_origin_writes`).
- File names from the host are hostile input: no slashes, control characters or leading dots;
  symlinks are ignored; uploads write to a temporary file and only appear when complete;
  an existing name is never overwritten (`report (1).pdf`).
- Files are shown inline only for PDF, images, video and plain text. Everything else,
  including HTML and SVG, downloads, so a file from the host can't run as a page on Sidecar.
- Clipboard snippets live in memory only and are gone on restart.
- The Pi can never open anything on the host by itself.

### Known gaps

- **The transfer area is not encrypted at rest yet.** Notes live in the encrypted vault; the
  transfer folder is plain files under `/var/lib/sidecar/transfer` (mode 0700, owner
  `sidecar`). Moving it into the vault, or clearing it on lock, is the next step.
- No "send to Sidecar" from the host's own file manager, by design (that would need a host app).
  A later optional host bridge can add it.

## 4. Companion apps (optional)

The browser page needs nothing on the host. Some hosts already have, or can run, an app made
for moving things between nearby devices. Sidecar can show up in those apps too. This is
always optional, and it means an app on the host, so it isn't "nothing to install".

### LocalSend (built)

[LocalSend](https://localsend.org/) is an open-source "send to nearby device" app for
Windows, macOS, Linux, Android and iOS, with a portable Windows build. `sidecar-hostlink`
includes a receiver that speaks its [v2 protocol](https://github.com/localsend/protocol)
(`crates/sidecar-hostlink/src/localsend.rs`).

- **Switch it on** in the LocalSend app section of `/host/`. It's off by default, and when off
  nothing listens. `SIDECAR_LOCALSEND=1` starts it switched on.
- **USB link only.** Every socket is bound to `usb0` (`SO_BINDTODEVICE`), so devices on Wi-Fi
  or the tailnet can't see or reach it.
- **Approve each transfer** on the page. Senders wait up to 60 seconds. You can also require a
  PIN (6 to 12 digits).
- **Files** go into the transfer area, with the same name checks and limits as browser
  uploads. Folder paths are flattened into names like `Holiday - photo.jpg`.
- **Text messages** go to the clipboard shelf.
- **Discovery** uses multicast `224.0.0.167:53317`. Sidecar announces itself and answers with
  the protocol's UDP reply, so it never connects to the host. The host always connects to
  Sidecar.
- **Plain HTTP**, not LocalSend's self-signed HTTPS. The traffic only crosses the USB cable.
  HTTPS mode can come later.

What's not built yet: sending from Sidecar to the host's LocalSend. That direction needs the
host to accept incoming connections, which Windows Firewall blocks on networks it marks
Public (a new USB adapter usually is), and allowing it needs admin. Downloads from the
browser page already cover that direction.

Tested off the Pi: a veth pair stood in for the USB link, and a client written from the
protocol README played the host. Discovery, registration, approval, file upload and a text
message all worked through the real sockets. It hasn't run against the real LocalSend app.

### KDE Connect (proposed, not built)

[KDE Connect](https://kdeconnect.kde.org/) (and GSConnect on GNOME) does more than LocalSend.
It can do things a browser page can't:

| Feature | Browser page | KDE Connect |
| :-- | :-- | :-- |
| Clipboard | One click each way | Syncs automatically both ways |
| Open a link on the host | Shown on the page; you click | Opens in the host's browser straight away (share plugin) |
| Files | Upload and download | Share both ways from the host's file manager |
| Notifications | Only while the page is open | Native notifications on the host |

Costs and risks:

- It needs the app on the host: KDE Connect for Windows (Microsoft Store or installer), the
  macOS build, or Linux packages. Managed computers often block these.
- The protocol (version 8) needs TLS with self-signed certificates, plus pairing by comparing
  a code on both sides. The Rust crate `kdeconnect-proto` is young (0.2).
- Firewall: the device that receives the UDP identity broadcast opens the TCP connection. If
  Sidecar broadcasts and the host connects out, Windows Firewall shouldn't get in the way.
  That needs checking on a real Windows host.
- Sidecar would only implement share, clipboard, ping and notifications. It would never send
  remote-input or run-command requests to the host.

Suggested order: LocalSend first (done), then KDE Connect if automatic clipboard sync and
opening links straight away are worth asking hosts to install an app.

## 5. Later: a portable browser for the host

Optional, never required. Sidecar could offer a portable browser build (for example Helium)
in the transfer area, for hosts whose own browser is old or locked down. On Windows a portable
app can run from the user's folder without admin, but SmartScreen, AppLocker or WDAC can block
it, and that counts as installing software on the host, so it stays an opt-in extra.

## 6. Check on real hardware

The code above is tested off the Pi with a fake sysfs tree, a dry run of the gadget script
into a plain folder, and a headless browser with a stand-in screen picker. These need a Pi
and real hosts:

1. **Windows 11, Sidecar gadget (`ncm`).** Plug in with no driver installed. Does Device
   Manager show a working network adapter (expected name "UsbNcm Host Device")? Does
   `http://10.12.194.1/` load?
2. **Windows 10 22H2**, same test. If NCM fails, try `rndis`.
3. **macOS** with `ncm`, then `ecm` if needed.
4. **Linux** (any desktop) with `ncm`.
5. **g_ether stays off.** After reboot with `--gadget sidecar`: `lsmod | grep g_ether` is empty
   and `sidecar-gadget status` shows `state: configured`.
6. **NetworkManager profiles** still come up on `usb0` in both shared and client (host
   Internet Connection Sharing) modes.
7. **Link status on `/host/`**: unplugged, plugged, and a power-only cable each show the right
   state; the host name appears in shared mode.
8. **Uploads of 1 GB+** through Caddy: speed and Pi memory while uploading.
9. **Clipboard and screen capture** in Chrome, Edge, Firefox and Safari once HTTPS is trusted.
10. **Printing** a PDF and an image to a real printer from Windows and macOS.
11. **SIDECAR drive** on Windows, macOS and Linux: does it appear next to the adapter, does
    `Start Sidecar.html` open the landing page, and does `refresh-drive` swap the contents
    (after Caddy's first start) without dropping the network?
12. **Lock on unplug** with the Pi on its own power: pull the cable and check the vault locks
    and the browser is signed out when plugged back in. Also check what the UDC state does on
    a cable pull and on host sleep (`cat /sys/class/udc/*/state`).
13. **LocalSend** on Windows 11 and macOS: does Sidecar show up on its own? (Windows Firewall
    may drop Sidecar's UDP reply; if so, add `10.12.194.1` by address in LocalSend.) Do
    approval, a 1 GB file and a text message work?

## Development off the Pi

```sh
SIDECAR_DATA_DIR=/tmp/sidecar SIDECAR_REQUIRE_REMOTE_USER=0 SIDECAR_HOSTLINK_MOCK=1 \
  cargo run -p sidecar-web
# open http://127.0.0.1:8080/host/  (localhost counts as a secure context)
deploy/gadget/test-gadget.sh       # dry run of the gadget script
```

`SIDECAR_HOSTLINK_MOCK=1` reports a fake host called HOST-LAPTOP. Other settings:
`SIDECAR_TRANSFER_DIR`, `SIDECAR_TRANSFER_MAX_FILE_MB`, `SIDECAR_TRANSFER_MAX_TOTAL_MB`,
`SIDECAR_USB_INTERFACE`.
