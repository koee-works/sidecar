# Power controls and phone rescue

Ways to turn the Sidecar off, put it to sleep, and fix its network from a phone when the
dashboard can't be reached.

## Power (Settings > Power)

| Action | What happens |
|---|---|
| **Sleep** | Vault locks. `sidecar-sleep.service` runs `sidecar-power sleep`: CPU governor `powersave`, Wi-Fi radio off unless it carries the internet (then Wi-Fi power saving), units listed in `/etc/sidecar/sleep-stop` stopped, LED flashes briefly every 3 s. USB and Bluetooth stay on, so the dashboard or the phone remote can wake it. |
| **Wake** | Stops the unit, which puts back exactly what sleep changed. |
| **Restart** | Vault locks; the helper starts `reboot.target` 2 s after answering. The page reconnects by itself. |
| **Shut down** | Vault locks; `poweroff.target` after 2 s. Safe to unplug once the green LED stops. |

The Pi 4 can't suspend to RAM, so "sleep" is a low-power mode, not real suspend. A restart
always comes back awake.

## Phone rescue (Settings > Phone rescue)

Both paths below send the same closed list of commands (`RescueCommand` in
`crates/sidecar-proto`): status, refresh network, undo the pending network change, list and
join Wi-Fi, rescue hotspot on/off, use the phone's internet, sleep, wake, restart, shut down.
None of them can read or change notes, files or settings.

### Bluetooth remote

- BLE GATT service `8f3c0a10-6b1e-4d6a-9a52-51dec0a00001` registered with BlueZ by the helper
  (`crates/sidecar-helper/src/bluetooth.rs`). Command characteristic `…0002` (write JSON),
  state characteristic `…0003` (read and notify JSON, up to 512 bytes).
- Both need an encrypted, authenticated link: only a phone paired with a passkey works.
- Pairing only during a 2-minute window opened from the dashboard. The Pi registers as a
  display-only agent; the dashboard shows the passkey to type on the phone. Phones that pair
  in the window become trusted.
- The advertisement carries the service UUID only (no name), and only while the remote is on
  and a phone is paired, or a pairing window is open.
- The phone page is `crates/sidecar-web/static/rescue/remote.html` (Web Bluetooth: Chrome on
  Android; iPhone Safari has no Web Bluetooth, so iPhones use the hotspot). It's static and
  published to GitHub Pages by `.github/workflows/remote-page.yml` at
  `https://koee-works.github.io/sidecar/remote/`, so the phone loads it over its own data.
  Turn Pages on once: repository Settings > Pages > Source: GitHub Actions.
- `--no-bluetooth` on the helper leaves all of this out.

### Use the phone's internet (Bluetooth tethering)

"Use my phone's internet" makes a NetworkManager `bluetooth`/`panu` profile
(`sidecar-bt-<address>`) and brings it up. The uplink policy treats Bluetooth PAN like a
phone hotspot. The phone must have Bluetooth tethering turned on. From the remote it uses
the phone sending the command; from the dashboard you pick a paired phone.

### Rescue hotspot

- WPA2 network `Sidecar-rescue-XXXX` with a generated 12-character password (shown in the
  dashboard, stored root-only in `/var/lib/sidecar-helper/rescue.json`). NetworkManager
  profile `sidecar-rescue`, shared mode, Pi at `10.42.99.1`.
- Starts by itself after 2 minutes without internet (once per outage; can be turned off).
  An automatic one stops when internet is back or after 10 minutes with no rescue command.
  One started by hand stays until turned off. While it's on, Wi-Fi can't carry internet.
- sidecar-web serves the rescue page on `10.42.99.1:8099` (bound with `IP_FREEBIND`, so it
  waits for the hotspot). The firewall redirects port 80 on that address to 8099 and drops
  8099 everywhere else. Requests for other host names get redirected to the address (captive
  portal probes) or refused (DNS rebinding). Writes need a same-origin `Origin`.
- Joining Wi-Fi from a phone runs the normal confirm-or-rollback change; the helper confirms
  it itself once the new network reaches the internet within 45 s, since the phone often
  loses its link while the radio switches.

### The radios

Raspberry Pi OS blocks every radio at first (`rfkill.default_state=0`). `sidecar-radio.service`
unblocks Bluetooth at every boot, and Wi-Fi once the owner has picked a country in setup or on
the Network page (`/var/lib/sidecar-helper/wifi-country`). The helper starts the same service
when the country changes, and when BlueZ refuses to switch Bluetooth on. Until a country is
picked, the hotspot can't start and the automatic start waits.

## Hardware checklist (not yet run on a Pi)

0. Fresh image: `rfkill list` shows Bluetooth unblocked and Wi-Fi blocked. Pick a country: Wi-Fi
   lists networks within a few seconds, `iw reg get` shows the country, and both survive a restart.

1. Sleep: governor switches to `powersave`, Wi-Fi off when not the uplink, LED pattern, wake
   restores all three. Measure current draw awake vs asleep.
2. Restart and shut down from the dashboard; the page shows the right screen and reconnects.
3. BlueZ accepts the GATT application and advertisement on the Pi 4's adapter
   (`bluetoothctl show`, `busctl tree org.bluez`).
4. Pair a Pixel or other Android phone: passkey appears on the dashboard, Chrome connects,
   each command works, an unpaired phone is refused.
5. Bluetooth tethering from Android and iPhone (iPhone supports PAN with Personal Hotspot).
6. Rescue hotspot: auto start after 2 minutes offline, phone joins, captive portal opens the
   page, join Wi-Fi from it, hotspot stops when internet returns.
7. Firewall: 8099 unreachable on usb0/wlan0 client addresses; port 80 on 10.42.99.1 reaches
   the rescue page, not Caddy.
