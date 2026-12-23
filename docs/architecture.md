# Architecture (prototype 1)

```
 Windows host                          Raspberry Pi 4 (Raspberry Pi OS Lite 64-bit)
 ┌──────────────┐   USB-C (RNDIS/ECM)  ┌───────────────────────────────────────────────┐
 │   browser    │ ───── 10.12.194.x ──▶│ Caddy :80/:443                                 │
 └──────────────┘                      │  ├─ auth.<domain>    ─▶ Authelia 127.0.0.1:9091│
                                       │  └─ sidecar.<domain> ─▶ forward_auth (Authelia)│
                                       │                       ─▶ sidecar-web :8080     │
                                       │                            │ Unix socket       │
                                       │                            ▼ /run/sidecar/     │
                                       │                       sidecar-helper (root)    │
                                       │                        ├─ NetworkManager D-Bus │
                                       │                        └─ tailscaled LocalAPI  │
                                       └───────────────────────────────────────────────┘
```

## Pieces

| Piece | Runs as | Job |
| :-- | :-- | :-- |
| `rpi-usb-gadget` | system | Makes the Pi a USB network adapter. Shares the Pi's own uplink (`10.12.194.1/28`), or takes the host's shared connection if the host offers one |
| Caddy | `caddy` | The only thing listening on the USB link. TLS, and the front door for every app |
| Authelia 4.39.20 | `authelia` | Sign-in. File-based users, SQLite, argon2id tuned to 64 MiB / 2 threads for the Pi |
| `sidecar-web` | `sidecar` (no privileges) | Dashboard (Home, Notes, Files, Remote, Network, Settings) and JSON API on localhost. Refuses any request without `Remote-User`. Holds the encrypted vault in `/var/lib/sidecar/vault` |
| `sidecar-helper` | root, group `sidecar` | A closed list of system actions. Socket mode 0660, so only `sidecar` and root can call it |
| `sidecar-addons` | root, group `sidecar` | Installs and runs optional apps in rootless containers, each under its own account. A closed list of actions, like the helper. See [addons.md](addons.md) |
| `guacd` (built from source, 1.6.0) | `guacd`, sandboxed | Remote desktop engine (RDP, VNC) for the Remote page. Localhost:4822 only; `sidecar-web` is its only client. Optional: SSH works without it. See [remote.md](remote.md) |
| `sidecar-portal` | `sidecar-portal` (no privileges but `CAP_NET_RAW`) | Captive portal sign-in proxy on port 8098, USB link only. Runs only while a sign-in is open (`sidecar-portal.path`). See [networking](networking.md#6-captive-portals-hotel-and-cafe-sign-in-pages) |
| `sidecar-update` | root, only while checking or updating | Downloads, verifies and installs new versions, and goes back if one doesn't work. See [updates.md](updates.md) |

## Helper protocol

One JSON request per connection, newline-terminated, one JSON response back. The actions
are an enum in `crates/sidecar-proto`; anything else fails to parse. The helper takes no
commands, paths or URLs from the caller.

| Action | Request | Backend |
| :-- | :-- | :-- |
| List Wi-Fi | `{"action":"wifi_list","rescan":false}` | NetworkManager over D-Bus (`GetAllAccessPoints`, optional `RequestScan`) |
| Tailscale status | `{"action":"tailscale_status"}` | `GET /localapi/v0/status` on `/var/run/tailscale/tailscaled.sock` |
| USB drives | `{"action":"usb_drives"}`, `{"action":"usb_drive_open","id":"sda1"}`, `usb_drive_eject {id}` | List USB file systems from sysfs and udev; mount or unmount one through `sidecar-usb-drive@.service` |
| Network status | `{"action":"network_status"}` | NetworkManager devices plus the networking controller: uplinks, USB mode and dashboard address, VPN profiles, pending change |
| Join Wi-Fi | `{"action":"wifi_connect","ssid":"…","passphrase":"…"}` | Checkpoint, `AddAndActivateConnection`, answers a pending change |
| Confirm / undo | `confirm_change {id, token}`, `rollback_change {id}` | `CheckpointDestroy` / `CheckpointRollback`, or restoring Tailscale prefs |
| Tailscale / Headscale | `tailscale_up {login_server, auth_key}`, `tailscale_down`, `tailscale_set_prefs {accept_routes, exit_node}` | LocalAPI `PATCH /localapi/v0/prefs`, `start`, `login-interactive`, `logout` when switching servers |
| WireGuard | `wireguard_import {name, config}`, `vpn_activate`, `vpn_deactivate`, `vpn_delete {name}` | NetworkManager `wireguard` connections named `sidecar-wg-<name>` |
| OpenVPN | `openvpn_import {name, config, username, password}`, then the same activate/deactivate/delete | NetworkManager `openvpn` connections named `sidecar-ovpn-<name>` |
| NetBird | `netbird_up {setup_key, management_url}`, `vpn_activate`/`vpn_deactivate {name: "netbird"}` | NetBird daemon JSON socket `/var/run/netbird-http.sock` |
| ZeroTier | `zerotier_join {network_id, allow_default}`, `zerotier_leave {network_id}`, or activate/deactivate with the network id | ZeroTier One local API on `127.0.0.1:9993`, token from `/var/lib/zerotier-one/authtoken.secret` |
| Settings | `net_settings_set {dashboard_on_networks, kill_switch}` | Writes `/var/lib/sidecar-helper/firewall.nft`, loaded by `sidecar-firewall.path` with `nft -f` |
| Updates | `update_status`, `update_check`, `update_install`, `update_auto_check {on}` | Starts the `sidecar-update-*` units; reads the status they leave |
| Captive portal | `portal_sign_in {open}` | Writes or removes `/run/sidecar-portal/session.json`, which starts or stops `sidecar-portal`; asks NetworkManager `CheckConnectivity` every 6 s while open |

Everything that can cut the browser off answers with a pending change and rolls back unless
confirmed. See [networking.md](networking.md).

## Web API

All under the Authelia-protected hostname. Writes need a same-origin request.

| Route | Purpose |
| :-- | :-- |
| `GET /api/vault`, `POST /api/vault/{setup,unlock,lock,recover,recovery-key}` | Vault state, unlock, recovery key |
| `GET/POST /api/notes`, `GET/PUT/DELETE /api/notes/{id}` | Notes (423 when the vault is locked, 409 on an edit conflict) |
| `/api/files/*` | Files, encrypted in the vault (see [files.md](files.md)) |
| `/api/drives/*` | USB drives plugged into the Pi (see [files.md](files.md#usb-drives)) |
| `/api/addons/*` | Add-ons: list, install, remove, options, and the folders the owner fills (see [addons.md](addons.md)) |
| `/api/sync` | Sync: state, connections, Sync now (see [sync.md](sync.md)) |
| `/api/remote/*` | Remote: saved SSH/RDP/VNC connections, SSH keys, trusted servers, and the session WebSockets (see [remote.md](remote.md)) |
| `POST /api/markdown` | Sanitised markdown preview |
| `GET /api/network`, `GET /api/wifi`, `POST /api/wifi/connect` | Network status, Wi-Fi list, join (answers a pending change) |
| `POST /api/net/{confirm,rollback}` | Keep or undo a pending network change |
| `POST /api/net/tailscale/{up,down,prefs}` | Tailscale on/off, subnet routes, exit node; `up` takes an optional `{login_server, auth_key}` for Headscale or key login |
| `POST /api/net/wireguard`, `POST /api/net/openvpn`, `POST /api/net/vpn/{name}/{up,down}`, `DELETE /api/net/vpn/{name}` | WireGuard and OpenVPN profiles |
| `POST /api/net/netbird/up` | NetBird login (setup key or sign-in link) |
| `POST /api/net/zerotier/join {network_id, allow_default?}`, `POST /api/net/zerotier/leave {network_id}` | Join or leave a ZeroTier network (pending changes) |
| `POST /api/net/settings {dashboard_on_networks?, kill_switch?}` | Dashboard on Wi-Fi (opt-in) and the VPN kill switch (pending change) |
| `GET /api/update`, `POST /api/update/{check,install}`, `PUT /api/update/auto-check {on}` | Software updates |
| `GET /api/tailscale` | Tailscale summary |

See [security.md](security.md) for the threat model.

## Development off the Pi

```sh
cargo test
cargo run -p sidecar-helper -- --mock --socket /tmp/sidecar/helper.sock &
SIDECAR_HELPER_SOCKET=/tmp/sidecar/helper.sock SIDECAR_DATA_DIR=/tmp/sidecar/data \
  SIDECAR_REQUIRE_REMOTE_USER=0 cargo run -p sidecar-web
# open http://127.0.0.1:8080/
```

`--mock` answers with sample data. `SIDECAR_REQUIRE_REMOTE_USER=0` skips the sign-in check,
for local development only.

## Not in this prototype

- The AI module. It will be an optional [add-on](addons.md), never part of the core.
- A real domain and publicly trusted certificates (Caddy DNS-01 once the domain is bought).
- Files and the app launcher.
- Routing the host's traffic through the VPN.
