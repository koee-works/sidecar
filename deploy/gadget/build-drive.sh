#!/usr/bin/env bash
# Builds the read-only "SIDECAR" drive image that the USB gadget shows to the host.
#
#   build-drive.sh OUTPUT.img
#
# Settings (environment, or /etc/sidecar/host.env written by sidecar-configure):
#   SIDECAR_DOMAIN   hostname suffix (default 10.12.194.1.sslip.io)
#   SIDECAR_PI_IP    the Pi's USB address (default 10.12.194.1)
#   SIDECAR_DRIVE_ADDRESSES  addresses the start page tries, space-separated (default: SIDECAR_PI_IP)
#   SIDECAR_CA_CERT  CA certificate to include (default: Caddy's local CA, if it exists)
#   SIDECAR_DRIVE_TEMPLATES  folder with the page templates (default: drive/ next to this script)
# Needs mkfs.fat (dosfstools) and mcopy (mtools). Runs without root.
set -euo pipefail

OUT="${1:?usage: build-drive.sh OUTPUT.img}"
[[ -r /etc/sidecar/host.env ]] && . /etc/sidecar/host.env
DOMAIN="${SIDECAR_DOMAIN:-10.12.194.1.sslip.io}"
PI_IP="${SIDECAR_PI_IP:-10.12.194.1}"
CA="${SIDECAR_CA_CERT:-/var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt}"
TEMPLATES="${SIDECAR_DRIVE_TEMPLATES:-$(cd "$(dirname "$0")" && pwd)/drive}"
ADDRESSES="${SIDECAR_DRIVE_ADDRESSES:-$PI_IP}"
VERSION="${SIDECAR_VERSION:-$(cat /usr/local/share/sidecar/VERSION 2>/dev/null || echo prototype)}"

[[ "$DOMAIN" =~ ^[a-z0-9.-]+$ ]] || { echo "build-drive: bad domain" >&2; exit 1; }
[[ "$PI_IP" =~ ^[0-9.]+$ ]] || { echo "build-drive: bad address" >&2; exit 1; }
[[ "$ADDRESSES" =~ ^[0-9.:\ ]+$ ]] || { echo "build-drive: bad addresses" >&2; exit 1; }
[[ "$VERSION" =~ ^[A-Za-z0-9._+-]+$ ]] || VERSION=prototype

tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
ca_note=""
if [[ -r "$CA" ]]; then
  cp "$CA" "$tmp/sidecar-ca.crt"
  ca_note="sidecar-ca.crt is Sidecar's certificate, for computers you own."
fi
for t in "Start Sidecar.html" "Help.html"; do
  sed -e "s/__DOMAIN__/$DOMAIN/g" -e "s/__PI_IP__/$PI_IP/g" -e "s/__VERSION__/$VERSION/g" \
      -e "s/__ADDRESSES__/$ADDRESSES/g" \
      -e "s|__CA_NOTE__|$ca_note|g" "$TEMPLATES/$t.tmpl" > "$tmp/$t"
done
# CRLF so old Notepad shows it properly.
sed 's/$/\r/' "$TEMPLATES/README.txt" > "$tmp/README.txt"

# 2 MiB FAT12 volume labelled SIDECAR. Written to a temporary name, then renamed, so a
# running gadget keeps reading the old image until it's told to switch.
rm -f "$OUT.new"
mkfs.fat -C -n SIDECAR -F 12 "$OUT.new" 2048 >/dev/null
for f in "$tmp"/*; do
  mcopy -i "$OUT.new" "$f" "::/$(basename "$f")"
done
mv -f "$OUT.new" "$OUT"
echo "build-drive: wrote $OUT ($(ls "$tmp" | tr '\n' ' '))"
