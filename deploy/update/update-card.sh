#!/bin/bash
# Puts a Sidecar update on the card from another computer, without erasing anything. It's how
# a card written with v0.5.0 or earlier gets its first version that can update itself, and how
# a Sidecar without internet gets a newer one. The account, notes, files and settings stay.
#
# On a Linux computer, with Sidecar shut down and its card plugged in and both of its drives
# (bootfs and rootfs) open:
#
#   sudo bash update-card.sh
#
# It downloads the newest version, checks its signature and leaves it on the card. The Sidecar
# installs it at its next start, restarts, and goes back to the old version if the new one
# doesn't work. Needs curl, openssl, xz and python3, which most Linux computers have.
#
# Options:  --rootfs DIR   where the card's rootfs drive is, if it isn't found
#           --from DIR     use the update files in DIR instead of downloading them
#           --key FILE     check them against this public key (for tests)
set -euo pipefail

# The same key as deploy/update/release-key.pub (a test checks).
RELEASE_KEY='-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAP9Xmh8BPwojRmq/ARnFnKs04/GwDR205KG7ekJK9izM=
-----END PUBLIC KEY-----'
RELEASES=https://github.com/koee-works/sidecar/releases
API='https://api.github.com/repos/koee-works/sidecar/releases?per_page=30'

die() { echo "update-card: $*" >&2; exit 1; }
ROOT="" FROM="" KEY_FILE=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --rootfs) ROOT="${2:?}"; shift 2 ;;
    --from) FROM="${2:?}"; shift 2 ;;
    --key) KEY_FILE="${2:?}"; shift 2 ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) die "unknown option: $1" ;;
  esac
done
[[ $EUID -eq 0 ]] || die "run it with sudo"
for tool in curl openssl xz python3; do
  command -v "$tool" >/dev/null || die "this computer needs $tool; install it and try again"
done

[[ -n "$ROOT" ]] || ROOT="$(findmnt -rn -o TARGET -S LABEL=rootfs 2>/dev/null | head -n 1 || true)"
[[ -n "$ROOT" ]] || die "open the card's rootfs drive in the file manager first"
# findmnt writes spaces in a folder's name as \x20.
ROOT="$(realpath "$(printf '%b' "$ROOT")")"
[[ "$ROOT" != / ]] || die "that's this computer's own disk, not the card"
[[ -f "$ROOT/etc/sidecar/image" ]] || die "$ROOT isn't a Sidecar card"
[[ -e "$ROOT/var/lib/sidecar-firstboot.done" ]] || die "this Sidecar was never started; write the newest image to the card instead"
[[ ! -e "$ROOT/var/lib/sidecar-update/trial.json" ]] || die "the last update isn't finished; start the Sidecar and give it a few minutes first"
[[ -w "$ROOT/etc" ]] || die "the card is read-only"

W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
fetch() { curl -fsSL --proto =https --proto-redir =https --retry 3 -o "$2" "$1" || die "couldn't download $1"; }

if [[ -z "$FROM" ]]; then
  FROM="$W/download"
  mkdir "$FROM"
  echo "Looking for the newest version..."
  fetch "$API" "$W/releases.json"
  TAG="$(python3 -I - "$W/releases.json" <<'PY'
import json, re, sys
found = []
for r in json.load(open(sys.argv[1])):
    v = re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", r["tag_name"])
    if v and not r["draft"] and any(a["name"] == "sidecar-update.json.sig" for a in r["assets"]):
        found.append((tuple(map(int, v.groups())), r["tag_name"]))
print(max(found)[1] if found else "")
PY
)"
  [[ -n "$TAG" ]] || die "no version that can be installed this way has been published yet"
  fetch "$RELEASES/download/$TAG/sidecar-update.json" "$FROM/sidecar-update.json"
  fetch "$RELEASES/download/$TAG/sidecar-update.json.sig" "$FROM/sidecar-update.json.sig"
fi

# Nothing from the download is used before this says it's genuine.
if [[ -n "$KEY_FILE" ]]; then cp "$KEY_FILE" "$W/key.pub"; else echo "$RELEASE_KEY" > "$W/key.pub"; fi
openssl pkeyutl -verify -rawin -pubin -inkey "$W/key.pub" \
  -in "$FROM/sidecar-update.json" -sigfile "$FROM/sidecar-update.json.sig" >/dev/null 2>&1 \
  || die "the update isn't signed by Sidecar's key, so it wasn't used"
read -r VERSION NAME SIZE SHA < <(python3 -I - "$FROM/sidecar-update.json" <<'PY'
import json, re, sys
m = json.load(open(sys.argv[1]))
p = m["payload"]
assert m["kind"] == "sidecar-update" and m["format"] == 1
assert re.fullmatch(r"sidecar-update-[A-Za-z0-9._-]+", p["name"]) and re.fullmatch(r"v[0-9A-Za-z.-]+", m["version"])
print(m["version"], p["name"], int(p["size"]), p["sha256"])
PY
)
[[ -n "${SHA:-}" ]] || die "the update's description makes no sense"
OLD="$(cat "$ROOT/usr/local/share/sidecar/VERSION" 2>/dev/null || echo unknown)"
[[ "$OLD" != "$VERSION" ]] || die "this card already has $VERSION"
if [[ ! -f "$FROM/$NAME" ]]; then
  echo "Downloading $VERSION ($((SIZE / 1000000)) MB)..."
  fetch "$RELEASES/download/$VERSION/$NAME" "$FROM/$NAME"
fi
echo "$SHA  $FROM/$NAME" | sha256sum -c --quiet - || die "the download is damaged; try again"

FREE="$(df -B1 --output=avail "$ROOT" | tail -n 1)"
(( FREE > SIZE + 50000000 )) || die "there isn't enough room on the card"

# The updater and the unit that starts it at the next boot come from the update itself.
UNIT=sidecar-update-staged.service
tar -xJf "$FROM/$NAME" -C "$W" usr/local/bin/sidecar-update "usr/local/share/sidecar/deploy/systemd/$UNIT"
S="$ROOT/var/lib/sidecar-update"
install -d -m 0755 -o root -g root "$S"
rm -rf "$S/staged" "$S/staged.new"
install -d -m 0755 -o root -g root "$S/staged.new"
install -m 0644 -o root -g root "$FROM/sidecar-update.json" "$FROM/sidecar-update.json.sig" "$FROM/$NAME" "$S/staged.new/"
install -m 0755 -o root -g root "$W/usr/local/bin/sidecar-update" "$S/guard"
install -m 0644 -o root -g root "$W/usr/local/share/sidecar/deploy/systemd/$UNIT" "$ROOT/etc/systemd/system/$UNIT"
install -d -m 0755 "$ROOT/etc/systemd/system/multi-user.target.wants"
ln -sfn "/etc/systemd/system/$UNIT" "$ROOT/etc/systemd/system/multi-user.target.wants/$UNIT"
sync
mv "$S/staged.new" "$S/staged"
echo "Writing to the card..."
sync

cat <<EOF
Done: $VERSION is on the card (it has $OLD now).
Eject both drives, put the card back in the Pi and plug it in. It starts as usual, installs
the update, and restarts by itself. Give it about five minutes before you unplug it.
If Settings still shows $OLD after that, connect Sidecar to the internet (Network page): it
may have to download parts this version needs, and installs by itself once it can.
EOF
