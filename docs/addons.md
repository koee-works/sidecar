# Add-ons

Add-ons are optional apps that run on the Sidecar beside its own: Navidrome (music),
Kiwix (offline Wikipedia), FreshRSS (news feeds) and Vaultwarden (passwords) today, later an AI
assistant and a calendar. Nothing is installed until the owner picks it on the **Add-ons**
page (`#/addons`). The core (Notes, Files, Remote, Network, Settings) never depends on one.

An add-on is someone else's program, so Sidecar treats it like a guest:

| Question | Answer |
| :-- | :-- |
| Where does it run? | In a container (rootless Podman) under a Linux account of its own, without privileges, with a read-only program and limits on memory and processes |
| What does it see? | Its own data, and read-only the folders the owner fills for it on the Files page. Never notes, files, passwords or other add-ons |
| What can it reach? | Only what its manifest says: nothing, the internet, or the internet and the home network. Never the Sidecar's own services. With "nothing", its page can't load from or send to other sites through the browser either |
| How does its page open? | At its own address, `https://<id>.apps.<domain>/`, behind the same sign-in. The dashboard shows it in a sandboxed frame. It never receives the sign-in cookie |
| What if the card is stolen? | Its data is encrypted with a key made from the vault's. Locking the vault stops it and closes its folder |
| Who can add one? | The Sidecar's owner. The catalog in this repository (`deploy/addons/`) is reviewed like the rest of the code. Anything else installs [from a file](#install-from-a-file) and is marked **Not reviewed**. Either way the image is pinned to an exact build |

## Pieces

```
browser ─▶ Caddy ─ sidecar.<domain> ──▶ sidecar-web ── /run/sidecar-addons/addons.sock ─▶ sidecar-addons (root)
             │                                                                              │ writes a unit, a Caddy
             └─ music.apps.<domain> ─ sign-in ─▶ 127.0.0.1:8200 ─▶ container ◀── starts ────┘ site and nft rules
```

`sidecar-addons` (crate `crates/sidecar-addons`) is the manager. It is separate from
`sidecar-helper` because it has to run programs (Podman, `useradd`, `nft`), which the helper
never does. It takes a closed list of actions, one JSON line each: `list`, `unlock {key}`,
`lock`, `install {id}`, `review_file {file}`, `install_file {file}`, `remove {id, delete_data}`
and `set_options {id, settings, keep_running}`. A file can only ask for what `manifest.rs`
allows: never a command, a path on the Sidecar or a container option.

What belongs to an add-on:

| Thing | Where |
| :-- | :-- |
| Linux account | `sc-<id>`, with 65,536 user ids for inside the container |
| Program (the image) | `/var/lib/sidecar-addons/images/<id>` |
| Data, encrypted | `/var/lib/sidecar-addons/data/<id>`: `app/` is the add-on's, `folders/<name>/` the owner's |
| Service | `/run/systemd/system/sidecar-addon-<id>.service`, written at each start |
| Front-door site | `/etc/caddy/addons/<id>.caddy`, rewritten when the manager starts |
| Firewall | table `inet sidecar_addons`, one chain per account. An add-on doesn't start unless it loaded |

The list of installed add-ons, with the manifests that came from files, is in
`/var/lib/sidecar-addons/state.json`.

## The vault and add-on data

- When the vault opens, `sidecar-web` derives a separate key from the vault key and sends it to
  the manager. It opens add-on folders and nothing else. The manager keeps it in memory only.
- Each folder uses Linux's own file encryption (ext4 fscrypt): Adiantum, which is quick on the
  Pi 4's CPU, or AES where the kernel lacks it. Names and contents are both encrypted; sizes
  and dates are visible. The first install turns the feature on for the file system.
- When the vault locks, the manager stops the add-on first and then removes the key, since files
  a running program holds open would stay readable.
- **Keep running when the vault locks** (off by default) leaves one add-on running with its
  folder open, for example for music that plays longer than the vault's idle time. An add-on
  with `locks_with_vault` in its manifest, such as Vaultwarden, has no such choice.
- Uploads and copies end when the vault locks.

## Navidrome

[Navidrome](https://www.navidrome.org) (GPL-3.0) plays music. It runs unchanged,
with no network at all. Put songs in its **Music** folder on the Files page: from this computer, from Sidecar or from the transfer
area. It looks for new songs every hour (changeable), and signs the owner in by itself. Music
keeps playing while other Sidecar pages are open.

Until Sidecar has a publicly trusted certificate, a browser that hasn't installed Sidecar's
certificate has to accept the warning once for Navidrome's own address. The page says so and
offers a button for it.

It was called Music up to v0.7.0. Its `id` is still `music`, also in its address, because the
place and the encryption key of its data come from the `id`.

## Kiwix

[Kiwix](https://kiwix.org) (GPL-3.0) shows whole websites offline: Wikipedia, Wiktionary, Stack
Exchange, medical and repair guides. It has no network at all, so the books come from the owner:

1. Download a book (a `.zim` file) from [library.kiwix.org](https://library.kiwix.org). They
   run from a few MB to over 100 GB.
2. Put it in the **Kiwix books** folder on the Files page, like any other file.

It shows up within about 10 seconds. While Kiwix takes in a new or deleted book, its page is away
for a moment. A book that's still being copied isn't shown yet.

## FreshRSS

[FreshRSS](https://freshrss.org) (AGPL-3.0) follows news sites, blogs and podcasts. It reaches the
internet, to fetch them, but not the home network. It checks for new articles every hour while it runs
(changeable). By default that's while the vault is open; **Keep running when the vault locks** lets
it collect articles all day.

- Whoever signs in to Sidecar is its one user, called `sidecar` inside FreshRSS.
- Subscriptions from another reader come in as an OPML file, under **Subscription management →
  Import / export**.
- Phone apps that sync with FreshRSS can't connect: they can't get past Sidecar's sign-in.
- Extensions can't be added, because the program's own files are read-only.

## Vaultwarden

[Vaultwarden](https://github.com/dani-garcia/vaultwarden) (AGPL-3.0) keeps passwords. It's a small
server that works like Bitwarden's, with Bitwarden's web vault as its page. It has no network at all.

Three things stand between someone else and the passwords:

1. **Sidecar's sign-in**, as for every add-on.
2. **Sidecar's vault.** Vaultwarden runs only while the vault is open, and its folder is encrypted
   with the vault's key. It can't be set to keep running (`locks_with_vault`). When the vault
   locks, the dashboard closes its page too, and there's no button to open it in a tab of its own,
   since the dashboard couldn't close that one.
3. **Its own master password**, chosen when making an account in it. Vaultwarden encrypts with it in
   the browser, so neither Sidecar nor its recovery key can replace it when it's forgotten.

What to know:

- The Bitwarden phone apps, desktop apps and browser extensions can't connect: they can't get past
  Sidecar's sign-in. Copy passwords from the page instead.
- What asks the internet doesn't work: site icons, and checking passwords against known data breaches.
  The web vault ticks such a check when making an account, which would then fail, so the
  `start` script serves the page with the box unticked. Nothing else about the program is changed.
- Passkeys don't work inside the dashboard's frame.
- The passwords are only on this Sidecar. **Tools → Export** in Vaultwarden makes a copy; choose the
  encrypted format.

## Install from a file

**Add-ons → Install from a file** takes an `addon.toml`: a small text file that names the
program and what it needs. The page first shows what it asks for, and nothing is downloaded
until the owner agrees. The program itself comes from the public registry the file names, so
installing needs internet once.

- It runs in the same box as a reviewed add-on, with the same limits. The difference is that
  nobody has checked it, so it keeps a **Not reviewed** badge. What it does with files put in
  its own folder is up to whoever made it, and with network access it can send them away.
- **Updating:** install a newer file with the same `id`. The add-on keeps its data and settings
  and is stopped during the download. If the download fails, the old version runs on. A new
  version that downloads but doesn't start is not undone: install the older file again.
- A file can't use the `id` of a catalog add-on, so it can't pass for Navidrome or get at its data.
  If an add-on by that `id` was removed but its data kept, the page says that the new one will
  be able to read it.
- The page of one add-on can't send requests to another add-on or to the dashboard, although
  they share the sign-in: the front door checks where a request comes from.

## Making an add-on

An add-on is any web app in a container image. To run in Sidecar's box, the image has to:

- have a build for **arm64** (the Pi) on a public registry, such as GitHub's or Docker Hub;
- serve plain HTTP on one port above 1023, started by itself or by a `start` script;
- run without privileges, as the container's root (an ordinary account outside) or as the account
  number in `user`, and write only to its data folder and `/tmp` (64 MB). Its own
  files are read-only, and nothing on the data folder can be run as a program;
- work at the root of its own address, inside a frame.

Then write `addon.toml`:

```toml
id = "recipes"                  # 2 to 16 of a-z, 0-9 and single dashes. Never changes; `sync` is taken
name = "Recipes"
summary = "Keep recipes and shopping lists"
icon = "notebook-pen"           # from design/icons.json; anything else shows a default
version = "1.0"
website = "https://example.com" # optional
image = "ghcr.io/you/recipes@sha256:<64 letters and digits>"
download_mb = 40
data = "/data"                  # where the program keeps its data

[page]
port = 8080

[needs]
network = "none"                # or "internet", or "home" (internet and home network)
memory_mb = 128

# Optional: folders the owner fills on the Files page. The program can only read them.
[[folders]]
name = "Photos"
path = "/photos"
```

`docker buildx imagetools inspect ghcr.io/you/recipes:1.0` prints the digest: use the first
one, which covers every processor. These are all the fields; anything else is refused:

| Field | Meaning |
| :-- | :-- |
| `id`, `name`, `summary`, `icon`, `version`, `website` | How it's shown. `icon` is a Lucide name in `design/icons.json` |
| `image`, `download_mb` | The image with its `@sha256:` digest (the multi-platform index, with arm64) |
| `data` | Where the program keeps its data |
| `start` | Optional: a shell script (up to 4,000 characters) to run with the image's `/bin/sh` instead of its own start command. For images that write to `/etc`, need arguments or use a port below 1024. End it with `exec` and the program |
| `user` | Optional: the number of the account to run as inside the container, for a program that refuses to be root. 0 (root) by default |
| `locks_with_vault` | Optional: `true` for what must never stay open once the vault locks, such as passwords. The owner then can't choose **Keep running when the vault locks** |
| `[page] port` | The port its web page listens on |
| `[needs] network, memory_mb` | `none`, `internet` or `home`, and the memory limit (96 to 2048), which also has to hold Podman while it starts |
| `[[folders]] name, path` | Up to 4 folders the owner fills from the Files page, read-only for the add-on |
| `[env]`, `[[settings]]` | Fixed environment, and choices the owner can change. Not for secrets. In an `[env]` value, `{address}` becomes the add-on's own address (`https://<id>.apps.<domain>`) and `{dashboard}` the dashboard's, for a program that has to know them |

Navidrome's [`addon.toml`](../deploy/addons/music/addon.toml) is a complete example, and
[FreshRSS's](../deploy/addons/freshrss/addon.toml) shows `start` and `user`. Every add-on is behind Sidecar's sign-in (Authelia)
without asking for it, and no manifest can turn that off. The owner is
already signed in when a request arrives, with their name in the `Remote-User` header, so use
that instead of a login page if you can. If the add-on doesn't start, the Sidecar's log says
why: `journalctl -u sidecar-addon-<id>`.

## Adding an add-on to the catalog

1. Write `deploy/addons/<id>/addon.toml`, as above, and try it from the file first.
   Someone else's program keeps its own name (Navidrome, not Music). Plain names such as Music
   are for apps made for Sidecar.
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
by `deploy/addons/test-addons.sh` in CI: it installs Navidrome on a throwaway machine and checks
privileges, network, encryption, locking and removal, installs and updates an add-on from
a file, and runs Kiwix with a book, FreshRSS with a feed, and Vaultwarden through a lock.

## Not yet

- A signed catalog that updates without a new Sidecar version, and going back to the version
  before by itself.
- Programs inside the add-on file, for installing without internet or from a private registry.
- A limit on how much of the card an add-on's data may fill.
- Secret settings (API keys) and write access to a folder, which AI and a calendar will need.
- Not yet tried on a real Pi: memory use and the speed of encrypted folders.
