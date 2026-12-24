# Files

The Files page (`#/files`) is a three-column file manager. The left and right columns each show
a place you pick, for browsing and selecting files and folders. The narrower middle column is
always the transfer area. **Copy to …** sends the selection to the folder open in another column:
straight across, into the transfer area, or from the transfer area to either side.

Files that arrive in the transfer area from the `/host/` page or LocalSend show up by themselves.
It holds files only, so folders are skipped when copied there. In a narrower window the transfer
area moves below the two columns, and on a phone all three stack.

| Place | What it is | Where it lives |
| :-- | :-- | :-- |
| **Sidecar** | The owner's own files: folders, upload, download, rename, move, delete | Encrypted in the vault, `/var/lib/sidecar/vault/files/` |
| **Transfer area** (middle column) | The plain drop box the `/host/` page and LocalSend use | `/var/lib/sidecar/transfer/` (not encrypted) |
| **USB** | Drives plugged into the Pi's own USB ports: folders, upload, download, rename, delete | On the drive, not encrypted by Sidecar |
| **Synced** | Folders kept the same on a home server or in a cloud, shown while sync is on (see [sync.md](sync.md)) | Encrypted, `/var/lib/sidecar-addons/data/sync/folders/` |
| **Music** (for Navidrome) and other add-on folders | What you give an add-on to use, shown while it's installed. The add-on can read it, not change it | Encrypted, `/var/lib/sidecar-addons/data/<id>/folders/` (see [addons.md](addons.md)) |
| **This computer** | A folder on the host, through the host's own browser | Never stored on Sidecar unless copied in |

## Sidecar storage (encrypted)

- `files/index.enc`: the folder tree (names, sizes, dates), one small vault file. Names
  never appear on disk.
- `files/<random id>.scf`: each file's content, encrypted in 64 KiB chunks with
  XChaCha20-Poly1305 (the STREAM construction: chunk counter and last-chunk flag in the
  nonce, the file's path as associated data). Uploads and downloads stream; nothing needs
  the whole file in memory. A changed, reordered, swapped or truncated file fails its
  download instead of returning wrong bytes.
- Uploads are written as `.part-<id>` and renamed into place together with the index update,
  under one lock. Half uploads are removed at startup; blobs the index doesn't know are
  removed the first time the index is opened.
- Names are unique per folder ignoring case, so folders copy cleanly to Windows and macOS.
  Uploads and copies give a taken name a number (`report (1).pdf`); renames refuse it.
- Uploads are refused when they would leave less than 1 GB free on the disk.
- What leaks: the number and approximate sizes of files, and when they changed.
- Locking the vault hides everything (423 `vault_locked`). A download already running keeps
  its copy of the key until it finishes.

Copies between the transfer area and Sidecar happen on the Sidecar
(`POST /api/files/from-transfer`, `POST /api/files/{id}/to-transfer`), so the bytes don't
go through the browser.

## USB drives

Plug a drive into one of the Pi's USB-A ports and it shows up under **USB** within a few
seconds. Click it to open it. Files and folders can be copied between it and any other place, and
it can be uploaded to, tidied up and downloaded from like the Sidecar pane. Copies between the
drive, Sidecar and the transfer area don't go through the browser.

- **Eject before unplugging.** **Eject** finishes writing and closes every partition of the drive.
  It refuses while a copy to a drive is running. Pulling a drive out early costs at most the file
  being copied: files get their name once they're complete, and each change is flushed to the
  drive before the page says it's done. Windows may still offer to check the drive afterwards.
- **Nothing is overwritten.** A taken name gets a number. Names Windows can't hold (`a:b.txt`) are
  refused. Deleting is permanent: there's no trash.
- **Copies on a drive aren't encrypted**, even when they come from Sidecar's encrypted files.
- **Sometimes read-only:** a write-protected drive, or an NTFS drive Windows didn't shut down
  fully (unplugged without ejecting, or Fast Startup). Ejecting it properly in Windows fixes that.
- **Formats:** FAT, exFAT, NTFS, and Linux ext2/3/4. Encrypted drives (BitLocker, LUKS) and
  other formats (Apple's APFS and HFS+, Btrfs) are listed but can't be opened. Each partition is
  listed on its own; EFI and Windows recovery partitions are left out.
- **Not shown:** names starting with a dot, `System Volume Information`, `$RECYCLE.BIN`, links
  and devices. The pane says how many. A folder shows its first 5,000 items.
- **Linux drives keep their owners:** Sidecar acts as whoever owns the drive's top folder, usually
  the main user of the computer that formatted it, and new files belong to them. Other users'
  private files can't be opened.
- **Power:** the Pi and the drive share what the computer's USB port gives. Memory sticks
  are usually fine. A portable hard drive may draw too much and restart the Pi: use one with its
  own power supply, or a powered USB hub.

How it works: `sidecar-helper` lists USB file systems from sysfs and udev, leaving out any disk
the Pi is using (Sidecar may itself run from a USB SSD). Nothing is mounted until the owner opens
it with the vault unlocked. Then the helper starts `sidecar-usb-drive@sda1.service`, which mounts
it at `/run/sidecar-usb/sda1` with `nosuid,nodev,noexec`; systemd unmounts it when the drive is
unplugged. `sidecar-web` reads it with `openat2`, refusing links and anything outside the drive.
Once opened, a drive stays mounted until it's unplugged or the Pi restarts, but the page needs
the vault unlocked to read it.

## This computer

The host installs nothing, so host files are reached only through the page:

- **Chrome and Edge** (File System Access API): **Open a folder** asks the browser, which asks
  the owner. The pane can then browse that folder and its subfolders, make folders, delete,
  and save copies into it. The folder is remembered (IndexedDB) and **Reopen** asks again.
  Sidecar never sees anything outside the chosen folder, and only while the page is open.
- **Firefox and Safari**: no folder access. **Choose a folder** or **Choose files** shows the
  picked files read-only, so they can be copied to Sidecar. Copies *to* this computer are
  ordinary downloads into the Downloads folder.
- Files dragged from the desktop onto a Sidecar or transfer pane upload there.

## Viewing files

Clicking a file opens it in the viewer, a dialog over the page with buttons (and arrow keys) for the
files before and after it. It works the same in every place. The browser does the decoding, so
nothing is converted on the Pi.

| Kind | Shown as |
| :-- | :-- |
| Images: PNG, JPEG, GIF, WebP, AVIF | the picture, fitted to the window |
| Video: MP4, M4V, WebM | a player, if the browser knows the format inside |
| Audio: MP3, M4A, AAC, FLAC, Ogg, Opus, WAV | a player |
| Markdown | formatted, with the same cleaned-up HTML as Notes |
| Text, logs, CSV, JSON, code | plain text |
| PDF | opens in a browser tab |
| Everything else, such as Office files, HEIC, MOV, MKV | downloads |

- **Skipping ahead** works because content requests answer `Range`. An encrypted file is decrypted
  from the chunk that holds the first byte asked for. Each chunk still proves itself, but only
  reading a file to its end shows that it wasn't cut short.
- **Long text files** show their first 500 KB.
- **The vault:** content being played or shown counts as using it, so it doesn't lock while a film is
  loading. When it does lock, the viewer closes.
- **Safety:** only types that can't run script open in the browser (`inline_type()` in
  `sidecar-hostlink`, mirrored in `static/js/viewer.js`). Text is put on the page as text, never as HTML.

## API

| Method and path | Does |
| :-- | :-- |
| `GET /api/files?folder=ID` | list a folder (top level without `folder`), with path and disk use |
| `POST /api/files/folders` | `{parent, name, rename_if_taken}` |
| `PUT /api/files/upload?parent=ID&name=NAME` | body is the file |
| `GET /api/files/{id}/content[?inline=1]` | the file |
| `PATCH /api/files/{id}` | `{name?, parent?}` rename or move (`parent: null` = top level) |
| `DELETE /api/files/{id}` | a file, or a folder and everything in it |
| `POST /api/files/from-transfer` | `{name, parent, remove}` |
| `POST /api/files/{id}/to-transfer` | copy into the transfer area |
| `GET /api/drives` | USB drives plugged in, with their state |
| `POST /api/drives/{id}/{open,eject}` | open one; finish writing and close it |
| `GET /api/drives/{id}/files?path=A/B` | list a folder |
| `GET /api/drives/{id}/content?path=A/B.pdf[&inline=1]` | the file |
| `PUT /api/drives/{id}/files?path=A/B&name=NAME` | body is the file |
| `POST /api/drives/{id}/folders` | `{path, name, rename_if_taken}` |
| `PATCH /api/drives/{id}/item` | `{path, name}` rename |
| `DELETE /api/drives/{id}/item?path=A/B` | a file, or a folder and everything in it |
| `POST /api/drives/{id}/copy` | `{path, to: "vault", "transfer" or "drive", parent, drive}` copies off the drive |
| `POST /api/drives/{id}/copy-in` | `{from: "vault" or "transfer", item, path}` copies onto the drive |
| `GET /api/drives/copied` | bytes read by the copy in progress |

## Not yet


- PDFs inside the viewer, and converting formats the browser can't play.
- Drag and drop between columns, and folder drops from the desktop (open the folder in a column).
- Search, thumbnails, sharing links.
- Not yet tried on a Pi: encryption speed on the Pi 4's CPU is the thing to measure.
