# Networking

Sidecar's networking layer has four jobs. The policy for each lives in
`crates/sidecar-net` (pure logic, unit-tested); `sidecar-helper`'s `netctl.rs` wires it to
NetworkManager and tailscaled, or to a simulated network under `--mock`.

**Status: built and tested against mocks only. Nothing here has run on a Pi yet.** The
"Check on the Pi" list at the end is what to verify first.

## 1. Uplink fallback chain

Best first: **Ethernet → known Wi-Fi → host sharing over USB → phone hotspot**. When none
works for 30 s, `network_status` reports `setup_needed` and the dashboard (always reachable
over the USB cable) offers Wi-Fi setup.

- NetworkManager keeps every available link up. Sidecar steers traffic with **route
  metrics**: the chosen uplink gets 100, the rest 200, 300, ... It changes them with
  `GetAppliedConnection` + `Reapply` (what `nmcli device modify` does), which doesn't drop
  connections and isn't written to the saved profile.
- **Hysteresis** stops flapping: a better link must stay healthy for 10 s before it takes
  over, and the current one must be unhealthy for 15 s before it's dropped (at once if it
  loses carrier). With no current uplink, the best healthy one is used straight away.
- **Healthy** means activated, a default route, and NetworkManager connectivity `full` (or
  `unknown`, in case its connectivity check is off). A link behind a **captive portal** is
  reported in `captive_portal` and `portal`, and not used until someone signs in (section 6).
- **Classification**: Wi-Fi that NetworkManager marks metered (Android hotspots announce
  this) is a phone hotspot; so is a USB-tethered phone (`rndis_host`, `cdc_ether`,
  `cdc_ncm`, `ipheth`). `usb0` is host sharing; the gadget's own bridge ports are ignored.

The order is a `Policy` value, ready to become a user setting.

## 2. Apply, confirm, roll back

Any change that can cut the browser off (joining Wi-Fi, starting or stopping a VPN,
Tailscale exit node or subnet routes, turning Tailscale off) runs like this:

1. Snapshot. For NetworkManager this is a **checkpoint** (`CheckpointCreate` over all
   devices, timeout = window + 15 s), so NetworkManager rolls back by itself even if the
   helper dies. For Tailscale it is the patch that restores the previous prefs.
2. Apply. If applying fails, roll back at once and report the error.
3. Answer `{id, token, description, rollback_in_secs}`. The token is 128 random bits.
4. The page keeps calling `POST /api/net/confirm {id, token}` until one gets through. That is
   the proof the browser can still reach the dashboard. The helper then commits
   (`CheckpointDestroy`).
5. No confirmation within the window (60 s, `--confirm-seconds`) → the helper rolls back
   (`CheckpointRollback` / undo patch). `POST /api/net/rollback {id}` undoes it early.

One change at a time; a second is refused until the first is settled. At startup the helper
rolls back any checkpoint left by a previous run, so an unconfirmed change never survives a
restart.

### Page flow

```js
const p = await api("POST", "/api/wifi/connect", { ssid, passphrase }); // pending change
// show: `${p.description}: confirm within ${p.rollback_in_secs}s`
for (let i = 0; i < p.rollback_in_secs; i += 2) {
  try { await api("POST", "/api/net/confirm", { id: p.id, token: p.token }); break; }
  catch (e) { if (e.status === 502) throw e; await sleep(2000); } // 502 = refused (expired)
}
```

## 3. VPN profiles

Version 1: tunnels carry **the Pi's own traffic** and give access to home services. Routing
the host's traffic through the tunnel comes later.

- **Tailscale** through the LocalAPI. `tailscale_up` sets `WantRunning` and, when the device
  needs authorising, starts an interactive login and returns the link (show it as a link and
  a QR code). `tailscale_set_prefs` sets subnet routes (`RouteAll`, to reach home services)
  and the exit node. Picking an exit node always sets `ExitNodeAllowLANAccess`, because on
  Linux tailscaled's routing table would otherwise capture the USB subnet too.
- **WireGuard** from a normal `wg-quick` file, stored as a NetworkManager `wireguard`
  connection named `sidecar-wg-<name>`, interface `wg-<name>`, not autoconnected. The
  importer is strict:
  - `PreUp`, `PostUp`, `PreDown`, `PostDown`, `SaveConfig`, `Table` are refused; Sidecar never
    runs commands from a VPN file.
  - Keys must decode to 32 bytes; endpoints must be `host:port`; DNS must be IP addresses.
  - `AllowedIPs` and `Address` may not overlap the USB link's subnet (`10.12.194.0/28`, or
    the host-sharing lease). A default route (`0.0.0.0/0`, or the two `/1` halves) is allowed
    and reported as `full_tunnel`; NetworkManager's policy routing keeps the on-link USB
    subnet reachable.
  - The config is never logged (`Display` prints its size only).

- **OpenVPN** from a provider's `.ovpn` file, with a username and password when the file
  has `auth-user-pass`. Sidecar imports it itself (no `nmcli`, no programs run) into a
  NetworkManager `openvpn` connection named `sidecar-ovpn-<name>`; needs the
  `network-manager-openvpn` package. The importer:
  - refuses `up`, `down`, `script-security`, `plugin`, `setenv`, management and logging
    options, and anything else that runs programs or touches files;
  - requires certificates and keys **inline** (`<ca>`, `<cert>`, `<key>`, `<tls-auth>`,
    `<tls-crypt>`, ...), as provider downloads have them, and writes each to a root-only
    file under `/var/lib/sidecar-helper/openvpn/<name>/`;
  - refuses `route` lines over the USB link, keeps `redirect-gateway` as `full_tunnel`, and
    lists options NetworkManager has no equivalent for in the helper's log.
  Routes the *server* pushes can't be checked in advance; if one cuts the dashboard off, the
  missing confirmation rolls the change back.
- **NetBird** through its daemon's HTTP/JSON socket (NetBird client 0.75 or later, installed
  with `netbird service install --enable-json-socket`). `netbird_up` logs in with a setup key,
  or without one answers a sign-in link and code and finishes the login in the background
  once the user has signed in. A self-hosted management URL is optional. Connecting and
  disconnecting (`vpn_activate`/`vpn_deactivate` with name `netbird`) are pending changes.
- **Headscale** is Tailscale with a self-hosted control server, so it uses the same
  tailscaled. `tailscale_up {login_server, auth_key}` with an `https://` server URL signs out
  of the current server, sets `ControlURL`, and signs in: with a pre-auth key straight away
  (`/localapi/v0/start`), without one through the server's sign-in link. Passing
  `https://controlplane.tailscale.com` goes back to Tailscale's own servers. Switching
  servers is **not** a pending change: the old sign-in is gone and can't be restored
  automatically. The VPN list shows the server in the Tailscale entry's `detail`.
- **ZeroTier** through ZeroTier One's local API on `127.0.0.1:9993` (token read from
  `/var/lib/zerotier-one/authtoken.secret`; `--zerotier-dir` changes the directory). Joining
  and leaving are pending changes. Sidecar joins with managed addresses and routes, no global
  or DNS overrides, and a default route only when `allow_default` is set (`full_tunnel`).
  - Many networks are private: until the admin authorizes the device, the network shows
    *waiting for approval*, and the change description and `detail` name the device's
    ZeroTier address to authorize.
  - The controller decides routes, so they are checked after joining (up to 8 s for the
    configuration to arrive). A route or address over the USB link means Sidecar leaves at
    once and reports why. A guard on every tick does the same for a network that is approved
    later or changes its routes.
  - Networks appear in the VPN list under their 16-character id with kind `zerotier`;
    deactivating one leaves it, and delete is refused (leave instead).
  - The helper's systemd unit now allows `AF_INET`/`AF_INET6`, because this API is TCP on
    localhost. The helper still opens no other network connections.

Names `tailscale` and `netbird` are reserved; imported WireGuard and OpenVPN profiles share
one namespace.

Commercial VPN services that hand out WireGuard or OpenVPN files (Mullvad, Proton VPN, IVPN,
and most others) already work through those importers.

## 4. A stable dashboard address

`rpi-usb-gadget` switches `usb0` between two profiles: **shared** (the Pi is `10.12.194.1`
and serves DHCP/DNS to the host) and **client** (the host shares its internet and hands the
Pi an address: Windows ICS `192.168.137.x`, macOS `192.168.2.x`, Linux NM `10.42.0.x`).

- The **hostname is the identity**: the certificate and the sign-in cookie are tied to the
  name, so the name has to resolve right in both modes.
- In client mode the helper adds a **fixed alias**: `.250` in the host's subnet (for example
  `192.168.137.250`), or the nearest free address when that clashes or the subnet is small.
  Only the host and the Pi are on that cable, so no one else can hold it, and it's the same
  every time that host shares, unlike the DHCP lease.
- The name points at the current address: in shared mode the Pi's dnsmasq answers it
  (`/etc/NetworkManager/dnsmasq-shared.d/sidecar.conf`); in client mode the host asks its own
  DNS, so a public A record is needed. `address::public_record_update` decides when to update
  it (online, changed, never blanked). The publisher itself waits for the real domain; the
  host-connection work gets the certificate for the same name.
- Fallbacks: `http://10.12.194.1/` in shared mode, and `<hostname>.local` over mDNS.
- `network_status` reports `usb.mode` and `usb.dashboard_address` so other parts (the host
  bridge, the landing page) never hard-code an address.

With the temporary `sslip.io` names the address is part of the name, so it can't be stable
across modes until the domain is bought.

## 5. Keeping the host and the Pi apart

Decided with the UX flows (2026-12-19).

- **The USB link never becomes the host's way out.** In shared mode NetworkManager's dnsmasq
  gives the host an address but, through `/etc/NetworkManager/dnsmasq-shared.d/sidecar.conf`
  (`dhcp-option=3`, `dhcp-option=6`), no router and no DNS server. The helper also turns a
  shared USB profile's IPv6 from `shared` (which would advertise a route) to `link-local` at
  startup. The host keeps its own internet and DNS. Consequence: the host only finds the
  dashboard's name through public DNS (or the real domain later); offline, use the address.
- **The dashboard listens on Wi-Fi only when opted in.** By default TCP 80/443 and UDP 443
  answer on loopback, the USB link and `tailscale0` only. `net_settings_set
  {dashboard_on_networks: true}` opens them on every network. Changing it is a pending change.
- **Kill switch for full-tunnel VPNs** (on by default; `net_settings_set {kill_switch}`).
  While the user has a full-tunnel VPN on (WireGuard or OpenVPN default route, Tailscale exit
  node, ZeroTier `allow_default`), the Pi's own traffic may leave only through a tunnel.
  Still allowed: loopback, the USB link, tunnel interfaces, the VPN daemons' own traffic
  (WireGuard's fwmark `0x5c1de` set on import, tailscaled's and NetBird's marks, and the
  NetworkManager and ZeroTier cgroups), DHCP, IPv6 link-local, and the local network except
  its DNS. A tunnel that drops by itself keeps the switch holding: status shows
  `kill_switch {armed_for, blocking: true}` and the Pi has no internet until the tunnel is
  back or the user turns the VPN off. The armed list survives reboots
  (`/var/lib/sidecar-helper/killswitch`).

How it is applied: the helper renders Sidecar's own `inet sidecar` nftables table (in
`sidecar-net/src/firewall.rs`) to the root-only `/var/lib/sidecar-helper/firewall.nft`. The
helper still runs no programs: `sidecar-firewall.path` sees the file change and
`sidecar-firewall.service` loads it with `nft -f`, also at boot. The file replaces only that
table. Daemon cgroups that don't exist are left out, because `nft` refuses the whole file
otherwise; a restarted daemon gets a new cgroup, and the next tick reloads the rules.

## 6. Captive portals (hotel and cafe sign-in pages)

Some networks join fine but answer every web request with their own page until someone
accepts terms or enters a room number. Sidecar signs in to them **from the host's browser,
over the Pi's connection**, so the login belongs to the Pi and the host's own connection is
never touched.

1. **Detect.** NetworkManager's connectivity check (enabled by `sidecar-configure` in
   `/etc/NetworkManager/conf.d/90-sidecar-connectivity.conf`, every 60 s, against
   `http://network-test.debian.org/nm`) reports `portal`. The supervisor doesn't use the
   link, and `network_status` reports `portal {interface, network, sign_in}`.
2. **Open the page.** The Network page shows "*Network* wants you to sign in" with **Open
   sign-in page**. That calls `POST /api/net/portal {open: true}` (helper `portal_sign_in`),
   which writes `/run/sidecar-portal/session.json` (interface, the Pi's addresses there, that
   network's DNS servers, refused ranges, expiry; nothing secret). `sidecar-portal.path`
   starts `sidecar-portal`, and a new tab opens `http://<USB address>:8098/`.
3. **The proxy** (`crates/sidecar-portal`, rules in `sidecar-net/src/portal.rs`):
   - fetches the probe URL; a portal intercepts it, so the tab lands on the sign-in page;
   - fetches each page with sockets bound to the portal's interface (`SO_BINDTODEVICE`)
     and names resolved through that network's DNS server, never the VPN's;
   - maps pages to `/_p/<scheme>/<host>/<path>` and rewrites links, `Location`, form
     actions and cookies (path-scoped per site, `Secure`/`Domain` dropped) so the browser
     stays on the proxy; script-made `/x` requests go back to their site by `Referer`
     (or a cookie naming the last site);
   - refuses destinations on the Pi, the USB link, Tailscale's range, loopback, link-local
     and multicast; refuses requests that name it by host name (DNS rebinding); refuses
     HTTPS sign-in pages whose certificate doesn't check out;
   - is a separate origin (port 8098) and user from the dashboard, serves no scripts of its
     own, and runs only while a sign-in is open.
4. **Finish.** While the session is open the helper asks NetworkManager to re-check every
   6 s. When the network lets the Pi through, the session closes, the uplink is used, and the
   page shows "Signed in". Otherwise it closes after 10 minutes or on **Stop**.

**Firewall.** Port 8098 answers on the USB link only. While a sign-in is open (and the
proxy's cgroup exists), the proxy's own traffic may leave through the portal's interface
and the USB link, nothing else. With the **kill switch** holding, that exemption comes
before the switch's rejects: only the sign-in page goes around the VPN, and tunnels reconnect
once the network lets traffic through.

**Rescue hotspot.** A portal-only outage counts as offline, but the hotspot (which takes the
Wi-Fi radio, and with it the portal network) waits: indefinitely while a computer is on the
USB cable to sign in from, 10 minutes otherwise.

**Limits.** Rewriting is best effort. Plain forms and redirects (most portals) work; pages
that build absolute URLs in scripts, need IPv6, or use `__Secure-` cookies may not. The
fallback is the host sharing its internet over USB, or another network. Developing: see
"Developing without a Pi" (`--portal-session`, and `sidecar-portal --dev`).

## Developing without a Pi

```sh
cargo run -p sidecar-helper -- --mock --socket /tmp/sidecar/helper.sock --confirm-seconds 20
```

The mock is stateful: joins, VPN profiles, confirmation and rollback all behave. Magic
inputs: password `wrongpassword` fails; SSID `Captive Cafe` lands behind a portal (and
"signs in" 15 s after a sign-in is opened); an SSID starting with `Dead` joins without internet.

To try the sign-in proxy, give the mock helper `--portal-session /tmp/sidecar/portal.json` and
run `cargo run -p sidecar-portal -- --dev --session /tmp/sidecar/portal.json --listen
127.0.0.1:8098 --probe-url <a test page>`. `--dev` allows loopback destinations, uses the
system resolver, and doesn't bind to an interface.

## Check on the Pi

1. `Reapply` of `ipv4.route-metric` on Wi-Fi and on `usb0` (bridge) works without dropping
   the link; `ip route` shows the new metrics.
2. Checkpoint rollback after joining a Wi-Fi network restores the previous one and deletes
   the new profile.
3. Adding the `.250` alias with `Reapply` on the client profile keeps the DHCP lease, and the
   host can open `https://<name>/` on it.
4. `Ip4Connectivity` per device is populated (NetworkManager ≥ 1.16) and the portal state
   shows on a real captive network.
5. Android hotspot shows as metered; iPhone hotspot probably doesn't (mark it by SSID later).
6. WireGuard full tunnel keeps the dashboard reachable over `usb0`.
7. Tailscale exit node with LAN access keeps the dashboard reachable.
8. An OpenVPN provider file (for example Proton VPN) imports, connects, and survives a
   reconnect, with the certificate files readable by NetworkManager-openvpn.
9. NetBird setup-key login and browser sign-in through the JSON socket, and whether its
   routes or DNS ever cover the USB subnet.
10. Headscale: switching to a self-hosted server with a pre-auth key and with the sign-in
    link, and back to Tailscale's servers.
11. ZeroTier: the local API answers with the token from `authtoken.secret`; joining a private
    network shows *waiting for approval* with the right device address; after approval the
    routes appear and the dashboard stays reachable; a network with `allowDefault` keeps the
    USB link on-link.
12. USB link: Windows, macOS and Linux hosts get no default route and no DNS server from
    the Pi in shared mode (check `ipconfig /all` / `route print`), and IPv6 gives no route.
    Check NetworkManager doesn't pass its own router option to dnsmasq over ours.
13. Firewall: `sidecar-firewall.service` loads the rules (`nft list table inet sidecar`);
    the dashboard doesn't answer on Wi-Fi until opted in, but SSH still does.
14. Kill switch: with a WireGuard full tunnel on, stop the tunnel's server; the Pi's traffic
    stops (no leak on wlan0), the dashboard still works over USB, and the tunnel reconnects
    by itself. Same for a Tailscale exit node and an OpenVPN provider.
15. Captive portal: on a real hotel or cafe network, NetworkManager reports `portal` within a
    minute; **Open sign-in page** shows the portal's page in the host's browser; signing in
    there brings the uplink up within ~10 s; the session file disappears and
    `sidecar-portal` exits. Check `SO_BINDTODEVICE` works with `CAP_NET_RAW` under the unit's
    sandbox, that the firewall loads with the proxy's cgroup rules, and the same with a
    WireGuard full tunnel and the kill switch on (the tunnel reconnects after sign-in).
