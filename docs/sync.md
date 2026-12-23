# Sync

Sync keeps folders on the Sidecar the same as a folder on a home server or in a cloud. It's off
until the owner turns it on, on the Sync page. Only files put in **Synced**, a place on the
[Files](files.md) page, ever leave the Sidecar.

**Status: tested against real servers on a PC (SSH, Windows share, S3, Syncthing at the other
end), not yet on a Pi, and not yet with real OneDrive, Dropbox, Google Drive or Nextcloud
accounts.**

## For owners

- Each connection has its own folder inside Synced, so files meant for home don't also go to a
  cloud.
- It works both ways, every 15 minutes while the vault is unlocked, or when you press **Sync
  now**. The Sync page changes how often. On a connection that counts data, such as a phone's,
  it only syncs when you press the button.
- **A file changed on both sides:** both versions stay. The newer one keeps its name; the other
  is beside it, as `report.conflict1.docx`. The Sync page lists them.
- **Many files deleted on one side:** nothing is deleted on the other until you say so. "Many"
  is more than a quarter of the files (more in small folders).
- **The vault locks:** syncing stops and Synced closes. A switch keeps it going until the
  Sidecar turns off.
- **Encryption at the other end** is a choice per connection, on by default for clouds. Names
  and contents are then unreadable there. Save the key the page shows: without it nobody can
  read those files.

### A server that runs Syncthing

Nothing has to change on the server. Choose **Linux server**, sign in over SSH as the user that
runs Syncthing, and give a folder that Syncthing shares (or one inside it). Syncthing passes the
files on to your other devices. Leave encryption off for that. Syncthing's own files
(`.stfolder`, `.stversions`, `.stignore`, unfinished downloads) stay out of Synced. If a file
changes on the Sidecar and on another device at the same moment, one of the two tools keeps both
versions, so the second one is called either `.conflict1` or `.sync-conflict-...`.

### Signing in to a cloud

The Sidecar can't receive a cloud's answer directly, since clouds send it to `localhost`. So the
browser ends on a page that can't be reached, and you paste that page's address into the Sync
page. Google Drive also needs a client ID of your own, since rclone's shared one is being
withdrawn.

## How it works

The engine is [rclone](https://rclone.org) (`bisync`). It isn't part of the image: turning sync
on downloads one pinned version from its GitHub releases and checks its SHA-256
(`engine()` in `crates/sidecar-addons/src/sync.rs`). To update it, change the version and both
sums there; Sidecars fetch it the next time the vault opens.

| Part | Where |
| :-- | :-- |
| Request types, checks on what was typed, rclone's settings and arguments, what its log means | `crates/sidecar-addons/src/sync.rs` |
| Running it: folder, schedule, sign-ins, sandbox | `crates/sidecar-addons/src/syncer.rs` |
| Web API: `/api/sync`, and `/api/addons/sync/folders/{connection}` for files | `crates/sidecar-web/src/sync_api.rs`, `addons_api.rs` |
| Pages | `static/js/sync.js`, `static/js/pages/sync.js`, `static/js/pages/files.js` |

`/var/lib/sidecar-addons/data/sync` is one folder encrypted with fscrypt, under a key derived
from the vault, like an add-on's data ([addons.md](addons.md)). It holds `folders/<name>` (the
files), and `private/` with passwords, tokens, the Sidecar's SSH key, and rclone's lists of what
was on both sides. Those lists hold file names in plain text, which is why they're in there.

Two things guard against losing files:

- A hidden file `.sidecar-sync` on both sides. If it's missing, the other end isn't the folder
  it was (an unplugged disk, a wrong share), and nothing is synced.
- `--max-delete`, and `--conflict-loser=num`, for the two cases above.

### Security

- rclone runs as `sidecar-sync`, a user of its own, in a unit that can write only to the folder
  above and can't see the vault, Sidecar's settings or its sockets. The firewall lets it reach
  the internet and the home network, not services on the Sidecar.
- The web app is in the group `sidecar-sync` to fill the folders. The engine could be tricked
  into leaving a link there, so the web app opens every path without following links.
- An SSH server's identity is shown before the first sign-in and fixed from then on.
- Passwords reach rclone through its settings file, never on a command line.
- What someone at the other end does to the files reaches the Sidecar: that's what sync is.
  They can't reach anything outside that connection's folder.

## Testing

`cargo test -p sidecar-addons` covers the checks and settings. The real thing, with servers in a
network namespace, runs in CI and on any throwaway machine with systemd and ext4:

```sh
sudo ADDONS_TEST=throwaway-machine deploy/addons/test-sync.sh target/debug/sidecar-addons
```

`sidecar-addons --mock` pretends to sync, for working on the pages: a server called `offline`
can't be reached, a folder with `many` in its name waits for an answer about deletions, and one
with `lost` has to be compared again.
