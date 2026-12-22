# Updates

Sidecar updates itself over its own internet connection: **Settings → Software update**. The
account, vault, notes, files, Wi-Fi networks and VPNs stay. If a new version doesn't work, the
Sidecar goes back to the one it had.

## Using it

- Once a day (and three minutes after it starts) the Sidecar asks GitHub whether there's a newer
  version. Nothing is installed until you press **Install**. The switch in Settings turns the
  daily check off; **Check for updates** always works.
- **Install** locks the vault, downloads the update, installs it, and restarts. Then the
  Sidecar checks for about a minute that everything runs before it settles on the new version.
- Unplugged in the middle? Nothing breaks. The next start puts the old version back, or carries
  on checking the new one if it was already installed.
- If an update didn't work, Settings says so, and `sidecar-update-problem.txt` on the card's
  **bootfs** drive has the log.

### From a computer, without internet on the Sidecar

[update-card.sh](../deploy/update/update-card.sh) puts the newest version on the card from a
Linux computer. **A card written with v0.5.0 or earlier needs this once**, because those versions
have no updater. After that, updates come over the air.

1. Shut Sidecar down from **Settings → Power**, and put its card in the computer.
2. Open both of the card's drives, **bootfs** and **rootfs**, in the file manager.
3. Download the script and run `sudo bash update-card.sh`.
4. Eject both drives, put the card back, and start Sidecar. It starts as usual, installs the
   update, and restarts by itself. Leave it plugged in for about five minutes.

If the version needs Debian packages the card doesn't have, the Sidecar waits for its own
internet connection (Wi-Fi, say) before it installs. It keeps working as it is until then. A card
from before v0.5.0 always needs this once, for the programs that run add-ons.

## What an update is

Each release carries, next to the image:

| File | What it is |
| :-- | :-- |
| `sidecar-update-vX.Y.Z.tar.xz` | Sidecar's own files, taken out of the image that CI built and boot-tested: programs, units, templates, and Authelia and guacd |
| `sidecar-update.json` | Version, size and SHA-256 of that file, and the Debian packages the version needs |
| `sidecar-update.json.sig` | Ed25519 signature of `sidecar-update.json` |

Raspberry Pi OS and Debian packages aren't upgraded by this, except that packages a version
newly needs get installed. The kernel isn't touched either. On the boot partition, only
`sidecar-configure` may add a start option (`cgroup_enable=memory`, for add-ons), and going back
leaves it there: older versions ignore it.

## How it installs

`sidecar-update` (`crates/sidecar-update`) does the work, in its own systemd units. The web app
can only ask the helper to start them; it can't choose a version or an address.

1. **Check** (`sidecar-update-check`, `-auto`): finds the newest release above the installed one
   and verifies its signature, so only real updates are ever offered.
2. **Download and unpack**: checks the size and SHA-256, and refuses files outside `/usr/local`,
   `/etc/systemd/system` and `/usr/lib/sysusers.d`. Installs missing Debian packages. A problem up
   to here changes nothing.
3. **Back up** every folder an update may change (`MANAGED` in `paths.rs`), and copy the updater
   itself to `/var/lib/sidecar-update/guard`. From now on that copy is in charge, so a broken new
   version can't take the way back with it.
4. **Install**: writes `trial.json`, copies the new files in, and runs the new version's
   `sidecar-configure`. If that fails, the old files go back at once, without a restart.
5. **Restart, on trial**: `sidecar-update-verify` waits up to six minutes for the helper, the web
   app, Caddy and Authelia to answer, for the add-on manager to run, and for the USB gadget, guacd and Tailscale to run if they
   ran before. All of it has to hold for 30 seconds.
6. **Keep or go back**: the backup is deleted, or put back followed by another restart.

`sidecar-update-recover` runs at the start of every boot. If it finds `trial.json` saying files
were still being copied, it puts the backup back. After three starts that never got to a verdict,
it does the same.

Authelia upgrades its database when it's updated and can't go back, so the database is copied
before the new version first starts. `/var/lib/sidecar` (vault, notes, files) isn't copied or
restored: **a release must be able to read what the one before it wrote, and the other way
round**. A change to the vault's format needs one release that reads both first.

## Rules for new versions

- New units, users and configuration are written by `deploy/sidecar-configure`, because updates
  run it. They don't run the image build (`stage-sidecar`) or `firstboot.sh`.
- New Debian packages go in `deploy/image/stage-sidecar/00-packages/00-packages`.
- A file that's dropped from the image stays on Sidecars that update. Remove it in
  `sidecar-configure` if that matters.

## Testing

CI updates the last release's image, and v0.4.1's (the oldest version that finishes its first
start), to the new one in an emulated Pi
(`deploy/update/update-test.sh`, in the **Image** workflow), then pulls the plug during an install,
then installs a version whose web app can't start, and checks each time that the right version
runs and the owner's data is still there. A release that fails this isn't published. The USB link
isn't emulated.

## The signing key

The private key is the repository's `SIDECAR_UPDATE_KEY` secret (Settings → Secrets and variables
→ Actions), used only by the **Release** workflow. The public key is
`deploy/update/release-key.pub`, built into the updater, and also in `update-card.sh`. To make
one:

```sh
openssl genpkey -algorithm ed25519 -out sidecar-update-key.pem     # the secret; keep a backup
openssl pkey -in sidecar-update-key.pem -pubout                    # release-key.pub
```

If the key is lost, Sidecars can't get updates any more, except from a card. If it's stolen,
change it right away. Either way, a change reaches Sidecars only through an update signed with the
old key: release a version that has the new public key in it, signed with the old one, and only
then replace the secret. The Release workflow stops when the two don't match, so that one release
needs the check skipped by hand.

Whoever can merge to `main` or change the workflows can publish an update. The signature protects
against a tampered download or release page, not against a stolen GitHub account.
