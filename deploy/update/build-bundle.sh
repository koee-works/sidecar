#!/usr/bin/env bash
# Makes a release's over-the-air update from the image CI built and boot-tested, so a Sidecar
# that updates gets the very files a freshly flashed one has.
#
#   build-bundle.sh ROOTFS|IMAGE.img[.xz] OUT_DIR KEY.pem
#
# KEY.pem is an Ed25519 private key (openssl genpkey -algorithm ed25519). Writes to OUT_DIR:
#   sidecar-update-VERSION.tar.xz   the files
#   sidecar-update.json             version, checksum, Debian packages needed
#   sidecar-update.json.sig         its signature
# Needs root for an image (loop mount), and tar, xz, openssl and python3. See docs/updates.md.
set -euo pipefail

SRC="$(realpath "${1:?usage: build-bundle.sh ROOTFS|IMAGE OUT_DIR KEY.pem}")"
OUT="$(mkdir -p "${2:?missing OUT_DIR}" && realpath "$2")"
KEY="$(realpath "${3:?missing KEY.pem}")"
die() { echo "build-bundle: $*" >&2; exit 1; }

W="$(mktemp -d)"
cleanup() {
  cd /   # out of the image, or it can't be unmounted
  mountpoint -q "$W/root" && umount "$W/root"
  rm -rf "$W"
}
trap cleanup EXIT

ROOT="$SRC"
if [[ -f "$SRC" ]]; then
  # shellcheck source=deploy/image/emulate.sh
  source "$(dirname "$0")/../image/emulate.sh"
  unpack_image "$SRC" "$W/disk.img"
  mkdir "$W/root"
  mount -o "ro,loop,offset=$(partition_offset "$W/disk.img" 2)" "$W/disk.img" "$W/root"
  ROOT="$W/root"
fi

VERSION="$(cat "$ROOT/usr/local/share/sidecar/VERSION")"
[[ "$VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "the image calls itself '$VERSION', which isn't a version"

# Only what the updater accepts (PAYLOAD_DIRS in crates/sidecar-update/src/paths.rs). Which
# units are enabled is left to sidecar-configure and the owner's own choices (USB mode).
cd "$ROOT"
FILES=(usr/local/bin usr/local/sbin usr/local/lib usr/local/share/sidecar)
for f in usr/lib/sysusers.d/{authelia,guacd}.conf \
         etc/systemd/system/{authelia,guacd}.service etc/systemd/system/sidecar-*.{service,path,timer}; do
  [[ -f "$f" && ! -L "$f" ]] && FILES+=("$f")
done
for must in usr/local/bin/{sidecar-web,sidecar-helper,sidecar-portal,sidecar-addons,sidecar-update,authelia} usr/local/share/sidecar/deploy/sidecar-configure; do
  [[ -x "$must" ]] || die "$must is missing from the image"
done

NAME="sidecar-update-$VERSION.tar.xz"
tar --sort=name --numeric-owner -c "${FILES[@]}" | xz -T0 -6 > "$OUT/$NAME"

python3 -I - "$OUT" "$NAME" "$VERSION" "$(du -sbc "${FILES[@]}" | tail -n 1 | cut -f1)" \
  "$ROOT/usr/local/share/sidecar/packages" <<'PY'
import hashlib, json, os, sys
out, name, version, unpacked, packages = sys.argv[1:]
data = open(os.path.join(out, name), "rb").read()
manifest = {
    "kind": "sidecar-update",
    "format": 1,
    "version": version,
    "payload": {"name": name, "size": len(data), "sha256": hashlib.sha256(data).hexdigest(), "unpacked": int(unpacked)},
    "packages": sorted(set(open(packages).read().split())),
}
with open(os.path.join(out, "sidecar-update.json"), "w") as f:
    json.dump(manifest, f, indent=2)
    f.write("\n")
PY
openssl pkeyutl -sign -rawin -inkey "$KEY" -in "$OUT/sidecar-update.json" -out "$OUT/sidecar-update.json.sig"
echo "build-bundle: $NAME, $(du -h "$OUT/$NAME" | cut -f1)"
