# Files

The Files page (`#/files`) is a simple two-pane file manager. Each pane shows one place, and
**Copy to …** sends the selection to the folder open in the other pane.

| Place | What it is | Where it lives |
| :-- | :-- | :-- |
| **Sidecar** | The owner's own files: folders, upload, download, rename, move, delete | Encrypted in the vault, `/var/lib/sidecar/vault/files/` |
| **Transfer area** | The plain drop box the `/host/` page and LocalSend use | `/var/lib/sidecar/transfer/` (not encrypted) |
| **Music** and other add-on folders | What you give an add-on to use, shown while it's installed. The add-on can read it, not change it | Encrypted, `/var/lib/sidecar-addons/data/<id>/folders/` (see [addons.md](addons.md)) |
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

Opening a file in the browser is limited to types that can't run script (PDF, images,
video, plain text), the same list as the transfer area. Everything else downloads.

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

## Not yet

- Seeking inside videos (no range requests on encrypted files yet).
- Drag and drop between panes, and folder drops from the desktop (use the other pane).
- Search, thumbnails, sharing links.
- Not yet tried on a Pi: encryption speed on the Pi 4's CPU is the thing to measure.
