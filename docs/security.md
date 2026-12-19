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

## Vault

- A random 256-bit data key encrypts each file with XChaCha20-Poly1305 and a random nonce.
- The data key is wrapped by a key derived from the vault passphrase with Argon2id
  (64 MiB, 3 passes, 2 lanes). The passphrase never leaves memory and is never stored.
- Each file's path is authenticated with it, so files can't be swapped or renamed unnoticed.
- Five wrong passphrases in a row lock unlocking for five minutes.
- Writes go to a temporary file, are synced, then renamed over the old one.
- Forgetting the passphrase means the data is gone. There's no recovery key yet.

Why a separate vault passphrase rather than the sign-in password: Authelia checks the
password and never hands it to the app, which is how it should be. A separate passphrase
also means a stolen Authelia session alone can't read notes once the vault has locked.

## Known gaps

- The sign-in is one factor. Passkeys and TOTP are enabled in Authelia; the access rule
  switches to `two_factor` once one is enrolled.
- Note titles and bodies are encrypted, but file sizes and modification times are visible.
- The data key sits in the web app's memory while unlocked. Root on the Pi can read it.
- No recovery key, export, or backup yet.
- Browsers keep what they rendered in their cache only when told; every response is
  `Cache-Control: no-store`, but the host's browser and OS are still the host's.
