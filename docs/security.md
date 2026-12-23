# Security model (prototype)

Sidecar is plugged into computers its owner doesn't fully trust. The host is treated as a
peripheral: it gets a browser view, not access to the Pi.

## Layers

| Layer | What it stops | Where |
| :-- | :-- | :-- |
| USB link only reaches Caddy | Host software poking at other services | Every service binds to `127.0.0.1` except Caddy |
| Authelia sign-in | Anyone using the host without the password | Caddy `forward_auth` on every request |
| `Remote-User` check in the app | Requests that reach port 8080 without going through Caddy | `security.rs` `require_user` |
| Same-origin check on writes | Another site in the host's browser using your Authelia cookie (CSRF) | `security.rs` `same_origin_writes` |
| Strict CSP, no inline script | Injected markup running code; notes loading tracking images | `security.rs` `security_headers` |
| Vault encryption | Someone who takes the SSD or SD card reading your notes | `vault.rs` |
| Vault auto-lock | A walked-away session exposing notes | Locks after 30 min idle, on demand, and on restart |
| Privileged helper with a closed action list | A bug in the web app becoming root | `sidecar-helper`, socket `0660` group `sidecar` |
| Signed updates | A tampered download or release page, or a bug in the web app, putting other software on the Sidecar. The updater installs only what the release key signed, and only newer versions | `sidecar-update`, see [updates.md](updates.md) |
| Add-ons in containers, each with its own account, address, encrypted folder and firewall rules | A bug (or worse) in someone else's program reaching your notes, the sign-in cookie, the network or root | `sidecar-addons`, see [addons.md](addons.md) |
| Sync runs as its own account in a sandbox that sees only the Synced folder; the web app follows no links there | A bug in the sync program, or a hostile server at the other end, reaching your notes, passwords or root | `sidecar-addons`, see [sync.md](sync.md) |
| Captive portal pages on their own origin and process | A hotel's sign-in page (untrusted HTML and scripts) reaching the dashboard, its cookie, or the vault | `sidecar-portal`: port 8098 (a different origin), own user, USB link only, destinations on the Pi refused, firewall pins it to the portal network |
| USB drives mounted only when the owner opens them, without devices, set-uid files or programs; links refused | A crafted drive running something, or leading the app to Sidecar's own files | `sidecar-usb-drive`, `drives.rs` |

## Vault

- A random 256-bit data key encrypts each file with XChaCha20-Poly1305 and a random nonce.
- The data key is wrapped twice, each time by a key derived with Argon2id (64 MiB, 3
  passes, 2 lanes): from the passphrase, and from a recovery key. Neither is stored.
- By default the passphrase is the account password. First-boot setup is the one moment the
  app sees that password (to hash it for Authelia), so it creates the vault from it then;
  after that the unlock screen asks for it again. A separate passphrase is an option.
- The recovery key is 160 random bits, shown once as 8 groups of 4 base32 characters. It
  sets a new passphrase after a forgotten password or an account reset
  (`POST /api/vault/recover`), and a new one can be made while unlocked (the old one stops
  working).
- Each file's path is authenticated with it, so files can't be swapped or renamed unnoticed.
- Five wrong passphrases or recovery keys in a row lock unlocking for five minutes.
- Writes go to a temporary file, are synced, then renamed over the old one.
- Losing both the passphrase and the recovery key means the data is gone.
- Changing the account password later doesn't change the vault's; there's no password
  change screen yet. When there is, it must re-wrap the vault key too.

Even in account-password mode, a stolen Authelia session alone can't read notes once the
vault has locked: unlocking needs the password itself, which Authelia never hands the app.

## Physical reset

A `sidecar-reset` file on the boot partition removes the account (data stays encrypted);
`sidecar-wipe` erases Sidecar's data too (see [image.md](image.md#reset)). Anyone holding
the card could do this, but a reset gives them an empty account, not the data: the vault
still needs the recovery key. Anyone holding the card can also read it directly, which is
why the data is encrypted.

On the flashed image, `sidecar-boot` also locks any Linux password set outside Sidecar
(such as by Raspberry Pi Imager) and turns SSH off, so Sidecar's account is the only way
in. `/etc/sidecar/keep-linux-users` opts out.

## Known gaps

- The sign-in is one factor. Passkeys and TOTP are enabled in Authelia; the access rule
  switches to `two_factor` once one is enrolled.
- Note titles and bodies are encrypted, but file sizes and modification times are visible.
- Add-ons share the Pi's kernel. A kernel bug could let one out of its container; the add-on's
  own account and firewall rules still apply then, but root on the Pi would not be stopped.
- `sidecar-addons` runs as root and starts programs, so it is a larger target than the helper.
  Only the web app can talk to it, and only to name an add-on or hand over an add-on file,
  whose every field is checked and which can't ask for commands, paths or container options.
- Files in Synced leave the Sidecar. Unless a connection is set to encrypt, whoever runs the other
  end can read them, and whoever can change them there changes them here.
- Add-ons from a file aren't reviewed. The box holds them to what the page said, but one with
  network access can send away anything its owner puts in it, one without can still use a link
  the owner clicks or another browser trick to call out from the owner's computer, and one can
  fill the card with data.
- The data key sits in the web app's memory while unlocked. Root on the Pi can read it.
- No export or backup yet.
- Updates cover Sidecar's own software. Debian's security fixes for the rest of the system aren't
  installed automatically yet.
- Captive portal sign-in: anything typed on a hotel's sign-in page goes to that hotel (as
  it would on any computer). The proxy carries it over plain HTTP on the USB cable between
  the host and the Pi; the Pi then uses HTTPS to the portal when the portal does.
- USB drives: the kernel reads the partition table and labels of anything plugged into the Pi,
  and its file system driver parses a drive once it's opened. A drive built to exploit a kernel
  bug there isn't stopped by any of this.
- Files copied to a USB drive leave the vault: they're plain files on the drive.
- Remote sessions: saved passwords and SSH private keys stay in the vault and never go to
  the browser, but while a session runs, the host's browser sees the remote screen or
  terminal and the host's keyboard types into it. A hostile host could watch or inject
  keystrokes, as with any computer you sign in from. RDP and VNC run through guacd, C code
  that parses what the remote computer sends; it is sandboxed and localhost-only. See
  [remote.md](remote.md).
- Browsers keep what they rendered in their cache only when told; every response is
  `Cache-Control: no-store`, but the host's browser and OS are still the host's.
