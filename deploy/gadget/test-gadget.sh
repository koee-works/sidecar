#!/usr/bin/env bash
# Dry run of sidecar-gadget.sh into a plain folder: checks the configfs tree it would build.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/udc/fe980000.usb"
check() { [[ "$(cat "$1")" == "$2" ]] || { echo "FAIL: $1 is '$(cat "$1")', want '$2'"; exit 1; }; }
for fn in ncm rndis ecm; do
  GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" SIDECAR_GADGET_FUNCTION=$fn "$here/sidecar-gadget.sh" start >/dev/null
  g="$tmp/g/sidecar"
  check "$g/UDC" fe980000.usb
  check "$g/os_desc/qw_sign" MSFT100
  [[ -L "$g/configs/c.1/$fn.usb0" && -L "$g/os_desc/c.1" ]] || { echo "FAIL: links for $fn"; exit 1; }
  [[ "$(cat "$g/functions/$fn.usb0/host_addr")" =~ ^02(:[0-9a-f]{2}){5}$ ]] || { echo "FAIL: mac"; exit 1; }
  case $fn in
    ncm) check "$g/functions/ncm.usb0/os_desc/interface.ncm/compatible_id" WINNCM ;;
    rndis) check "$g/functions/rndis.usb0/os_desc/interface.rndis/sub_compatible_id" 5162001 ;;
  esac
  GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" stop
  [[ ! -e "$g" ]] || { echo "FAIL: stop left $g"; exit 1; }
done
if SIDECAR_GADGET_FUNCTION=bogus GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" start 2>/dev/null; then
  echo "FAIL: bogus function accepted"; exit 1
fi
echo "gadget dry run: ok"
