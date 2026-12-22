# Add-ons

Add-ons are optional apps that run on the Sidecar beside its own: Music today, later an AI
assistant and a calendar. Nothing is installed until the owner picks it on the **Add-ons**
page (`#/addons`). The core (Notes, Files, Remote, Network, Settings) never depends on one.

An add-on is someone else's program, so Sidecar treats it like a guest:

| Question | Answer |
| :-- | :-- |
| Where does it run? | In a container (rootless Podman) under a Linux account of its own, without privileges, with a read-only program and limits on memory and processes |
| What does it see? | Its own data, and read-only the folders the owner fills for it on the Files page. Never notes, files, passwords or other add-ons |
| What can it reach? | Only what its manifest says: nothing, the internet, or the internet and the home network. Never the Sidecar's own services |
| How does its page open? | At its own address, `https://<id>.apps.<domain>/`, behind the same sign-in. The dashboard shows it in a sandboxed frame. It never receives the sign-in cookie |
| What if the card is stolen? | Its data is encrypted with a key made from the vault's. Locking the vault stops it and closes its folder |
| Who can add one? | Only the catalog in this repository (`deploy/addons/`), reviewed like the rest of the code. Each image is pinned to an exact build |

## Pieces

```
browser ─▶ Caddy ─ sidecar.<domain> ──▶ sidecar-web ── /run/sidecar-addons/addons.sock ─▶ sidecar-addons (root)
             │                                                                              │ writes a unit, a Caddy
             └─ music.apps.<domain> ─ sign-in ─▶ 127.0.0.1:8200 ─▶ container ◀── starts ────┘ site and nft rules
```

`sidecar-addons` (crate `crates/sidecar-addons`) is the manager. It is separate from
`sidecar-helper` because it has to run programs (Podman, `useradd`, `nft`), which the helper
never does. It takes a closed list of actions, one JSON line each: `list`, `unlock {key}`,
`lock`, `install {id}`, `remove {id, delete_data}` and `set_options {id, settings,
keep_running}`. Callers name an add-on from the catalog, never an image, path or command.

What belongs to an add-on:

| Thing | Where |
| :-- | :-- |
| Linux account | `sc-<id>`, with 65,536 user ids for inside the container |
| Program (the image) | `/var/lib/sidecar-addons/images/<id>` |
| Data, encrypted | `/var/lib/sidecar-addons/data/<id>`: `app/` is the add-on's, `folders/<name>/` the owner's |
| Service | `/run/systemd/system/sidecar-addon-<id>.service`, written at each start |
| Front-door site | `/etc/caddy/addons/<id>.caddy`, rewritten when the manager starts |
| Firewall | table `inet sidecar_addons`, one chain per account. An add-on doesn't start unless it loaded |

The list of installed add-ons is in `/var/lib/sidecar-addons/state.json`.

## The vault and add-on data

- When the vault opens, `sidecar-web` derives a separate key from the vault key and sends it to
  the manager. It opens add-on folders and nothing else. The manager keeps it in memory only.
- Each folder uses Linux's own file encryption (ext4 fscrypt): Adiantum, which is quick on the
  Pi 4's CPU, or AES where the kernel lacks it. Names and contents are both encrypted; sizes
  and dates are visible. The first install turns the feature on for the file system.
- When the vault locks, the manager stops the add-on first and then removes the key, since files
  a running program holds open would stay readable.
- **Keep running when the vault locks** (off by default) leaves one add-on running with its
  folder open, for example for music that plays longer than the vault's idle time.
- Uploads and copies end when the vault locks.

## Music

[Navidrome](https://www.navidrome.org) (GPL-3.0), unchanged, with no network at all. Put songs
in its **Music** folder on the Files page: from this computer, from Sidecar or from the transfer
area. It looks for new songs every hour (changeable), and signs the owner in by itself. Music
keeps playing while other Sidecar pages are open.

Until Sidecar has a publicly trusted certificate, a browser that hasn't installed Sidecar's
certificate has to accept the warning once for Music's own address. The page says so and
offers a button for it.

## Adding an add-on to the catalog

1. Write `deploy/addons/<id>/addon.toml`. Music's is an example; `manifest.rs` checks every
   field and refuses unknown ones, so there's no way to ask for more than this list:

   | Field | Meaning |
   | :-- | :-- |
   | `id`, `name`, `summary`, `icon`, `version`, `website` | How it's shown. `icon` is a Lucide name in `design/icons.json` |
   | `image`, `download_mb` | The image with its `@sha256:` digest (the multi-platform index, with arm64) |
   | `data` | Where the program keeps its data |
   | `[page] port` | The port its web page listens on |
   | `[needs] network, memory_mb` | `none`, `internet` or `home`, and the memory limit |
   | `[[folders]] name, path` | Folders the owner fills, read-only for the add-on |
   | `[env]`, `[[settings]]` | Fixed environment, and choices the owner can change |

2. Add it to `CATALOG` in `crates/sidecar-addons/src/lib.rs`.
   To update one, change `version` and `image`. A Sidecar that gets the new catalog downloads
   the new build the next time the add-on starts, and keeps the old one while offline.
3. Make it trust the `Remote-User` header for sign-in if it can, and turn off update checks,
   telemetry and logs that name the owner's files (logs go to the unencrypted journal).

## Development and tests

```sh
cargo run -p sidecar-addons -- --mock --socket /tmp/sidecar/addons.sock &
# then start sidecar-web with:
#   SIDECAR_ADDONS_SOCKET=/tmp/sidecar/addons.sock SIDECAR_ADDONS_DATA=/tmp/sidecar/addons
```

`--mock` pretends to install and run add-ons, for working on the page. The real thing is tested
by `deploy/addons/test-addons.sh` in CI: it installs Music on a throwaway machine and checks
privileges, network, encryption, locking and removal.

## Not yet

- A signed catalog that updates without a new Sidecar version, going back to the version before,
  and installing from a file.
- Secret settings (API keys) and write access to a folder, which AI and a calendar will need.
- Not yet tried on a real Pi: memory use and the speed of encrypted folders.
