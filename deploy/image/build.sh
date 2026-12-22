#!/usr/bin/env bash
# Builds a flashable Sidecar image: Raspberry Pi OS Lite (64-bit, Trixie) with Sidecar,
# Caddy, Authelia, Tailscale and USB gadget networking built in.
#
#   deploy/image/build.sh BIN_DIR [WORK_DIR]
#
# BIN_DIR holds aarch64 builds of sidecar-web, sidecar-helper, sidecar-portal and sidecar-update (CI builds
# them on an arm64 runner). Needs Docker. Output: WORK_DIR/pi-gen/deploy/*.img.xz
#
# The image contains no secrets and no account. Each device generates its own secrets on
# first boot, and the owner creates the account in the browser at /setup.
set -euo pipefail

BIN_DIR="$(cd "${1:?usage: build.sh BIN_DIR [WORK_DIR]}" && pwd)"
WORK="${2:-$(pwd)/image-build}"
HERE="$(cd "$(dirname "$0")" && pwd)"
DEPLOY="$(cd "$HERE/.." && pwd)"
# shellcheck source=deploy/versions.env
source "$DEPLOY/versions.env"

PI_GEN_REPO="https://github.com/RPi-Distro/pi-gen.git"
PI_GEN_BRANCH="arm64"

for b in sidecar-web sidecar-helper sidecar-portal sidecar-update; do
  [[ -x "$BIN_DIR/$b" ]] || { echo "missing $BIN_DIR/$b" >&2; exit 1; }
  file "$BIN_DIR/$b" | grep -q aarch64 || { echo "$BIN_DIR/$b is not an aarch64 binary" >&2; exit 1; }
done

mkdir -p "$WORK"
if [[ ! -d "$WORK/pi-gen" ]]; then
  git clone --depth 1 --branch "$PI_GEN_BRANCH" "$PI_GEN_REPO" "$WORK/pi-gen"
fi
PG="$WORK/pi-gen"

# Our stage, after stage2 (Raspberry Pi OS Lite). Only our stage exports an image.
rm -rf "$PG/stage-sidecar"
cp -r "$HERE/stage-sidecar" "$PG/stage-sidecar"
touch "$PG/stage2/SKIP_IMAGES"

F="$PG/stage-sidecar/01-sidecar/files"
mkdir -p "$F/bin" "$F/authelia" "$F/deploy"
install -m 0755 "$BIN_DIR/sidecar-web" "$BIN_DIR/sidecar-helper" "$BIN_DIR/sidecar-portal" "$BIN_DIR/sidecar-update" "$F/bin/"

# Authelia, pinned and checksum-verified.
tmp="$(mktemp -d)"
curl -fsSL -o "$tmp/authelia.tgz" \
  "https://github.com/authelia/authelia/releases/download/v$AUTHELIA_VERSION/authelia-v$AUTHELIA_VERSION-linux-arm64.tar.gz"
echo "$AUTHELIA_SHA256_ARM64  $tmp/authelia.tgz" | sha256sum -c -
tar -xzf "$tmp/authelia.tgz" -C "$tmp"
install -m 0755 "$tmp/authelia" "$F/bin/authelia"
sed 's#/usr/bin/authelia#/usr/local/bin/authelia#' "$tmp/authelia.service" > "$F/authelia/authelia.service"
install -m 0644 "$tmp/authelia.sysusers.conf" "$F/authelia/authelia.sysusers.conf"
rm -rf "$tmp"

# Templates and scripts used on the device at first boot.
cp -r "$DEPLOY/caddy" "$DEPLOY/authelia" "$DEPLOY/systemd" "$DEPLOY/boot" "$DEPLOY/guacd" "$DEPLOY/gadget" "$F/deploy/"
install -m 0644 "$DEPLOY/versions.env" "$F/deploy/versions.env"
install -m 0755 "$DEPLOY/sidecar-configure" "$F/deploy/sidecar-configure"
grep -v "^#" "$HERE/stage-sidecar/00-packages/00-packages" > "$F/packages"
install -m 0755 "$HERE/firstboot.sh" "$F/firstboot.sh"
install -m 0755 "$HERE/firstboot-report.sh" "$F/firstboot-report.sh"
install -m 0644 "$HERE/sidecar-firstboot.service" "$F/sidecar-firstboot.service"

VERSION="${SIDECAR_VERSION:-$(git -C "$DEPLOY/.." describe --tags --always --dirty 2>/dev/null || echo dev)}"
# Shown on the SIDECAR drive's pages and in Settings, and compared with new releases.
echo "$VERSION" > "$F/VERSION"
cat > "$PG/config" <<EOF
IMG_NAME="sidecar-$VERSION"
RELEASE="trixie"
TARGET_HOSTNAME="sidecar"
LOCALE_DEFAULT="en_US.UTF-8"
TIMEZONE_DEFAULT="UTC"
KEYBOARD_KEYMAP="us"
KEYBOARD_LAYOUT="English (US)"
# Sidecar's own account (made in the browser at /setup) is the only way in. The Linux user
# exists because Raspberry Pi OS needs one, with a password nobody knows (thrown away here
# and replaced by a locked one in the image), and SSH stays off. Imager's customisation
# isn't used: cloud-init is left out, and sidecar-boot locks a password set by Imager anyway.
FIRST_USER_NAME="sidecar-admin"
FIRST_USER_PASS="$(head -c 32 /dev/urandom | base64 -w0)"
DISABLE_FIRST_BOOT_USER_RENAME=1
ENABLE_CLOUD_INIT=0
ENABLE_SSH=0
STAGE_LIST="stage0 stage1 stage2 stage-sidecar"
DEPLOY_COMPRESSION="xz"
COMPRESSION_LEVEL=6
EOF

cd "$PG"
./build-docker.sh
ls -lh "$PG/deploy/"
