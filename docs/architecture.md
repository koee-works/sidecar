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
| `sidecar-web` | `sidecar` (no privileges) | Dashboard and JSON API on localhost. Refuses any request without `Remote-User` |
| `sidecar-helper` | root, group `sidecar` | A closed list of system actions. Socket mode 0660, so only `sidecar` and root can call it |

## Helper protocol

One JSON request per connection, newline-terminated, one JSON response back. The actions
are an enum in `crates/sidecar-proto`; anything else fails to parse. The helper takes no
commands, paths or URLs from the caller.

| Action | Request | Backend |
| :-- | :-- | :-- |
| List Wi-Fi | `{"action":"wifi_list","rescan":false}` | NetworkManager over D-Bus (`GetAllAccessPoints`, optional `RequestScan`) |
| Tailscale status | `{"action":"tailscale_status"}` | `GET /localapi/v0/status` on `/var/run/tailscale/tailscaled.sock` |

New actions (join Wi-Fi, `tailscale up`, apply-and-confirm config with rollback) get added
here, one enum variant at a time.

## Development off the Pi

```sh
cargo test
cargo run -p sidecar-helper -- --mock --socket /tmp/sidecar/helper.sock &
SIDECAR_HELPER_SOCKET=/tmp/sidecar/helper.sock SIDECAR_REQUIRE_REMOTE_USER=0 cargo run -p sidecar-web
# open http://127.0.0.1:8080/
```

`--mock` answers with sample data. `SIDECAR_REQUIRE_REMOTE_USER=0` skips the sign-in check,
for local development only.

## Not in this prototype

- The AI module. It stays an optional add-on and will plug in beside `sidecar-web`, never
  into the core.
- A real domain and publicly trusted certificates (Caddy DNS-01 once the domain is bought).
- Notes, files and the app launcher.
- Routing the host's traffic through the VPN.
