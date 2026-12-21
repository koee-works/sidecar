#!/usr/bin/env bash
# Dry run of sidecar-gadget.sh into a plain folder: checks the configfs tree it would build.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/udc/fe980000.usb"
# A stand-in drive builder, so the test doesn't need dosfstools.
printf '#!/bin/sh\necho image > "$1"\n' > "$tmp/build"; chmod +x "$tmp/build"
export SIDECAR_DRIVE_BUILDER="$tmp/build" SIDECAR_DRIVE_IMAGE="$tmp/drive.img"
export RPI_GADGET_NM_CONF="$tmp/no-such-conf"
check() { [[ "$(cat "$1")" == "$2" ]] || { echo "FAIL: $1 is '$(cat "$1")', want '$2'"; exit 1; }; }
for fn in ncm rndis ecm; do
  GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" SIDECAR_GADGET_FUNCTION=$fn "$here/sidecar-gadget.sh" start >/dev/null
  g="$tmp/g/sidecar"
  check "$g/UDC" fe980000.usb
  check "$g/os_desc/qw_sign" MSFT100
  [[ ! -e "$g/functions/$fn.usb0/ifname" ]] || { echo "FAIL: ifname set without rpi-usb-gadget 1.1"; exit 1; }
  [[ -L "$g/configs/c.1/$fn.usb0" && -L "$g/os_desc/c.1" ]] || { echo "FAIL: links for $fn"; exit 1; }
  [[ "$(cat "$g/functions/$fn.usb0/host_addr")" =~ ^02(:[0-9a-f]{2}){5}$ ]] || { echo "FAIL: mac"; exit 1; }
  check "$g/functions/mass_storage.usb0/lun.0/ro" 1
  check "$g/functions/mass_storage.usb0/lun.0/file" "$tmp/drive.img"
  [[ -L "$g/configs/c.1/mass_storage.usb0" ]] || { echo "FAIL: drive not linked"; exit 1; }
  case $fn in ncm) b=0x0101 ;; rndis) b=0x0102 ;; ecm) b=0x0103 ;; esac
  check "$g/bcdDevice" $b
  case $fn in
    ncm) check "$g/functions/ncm.usb0/os_desc/interface.ncm/compatible_id" WINNCM ;;
    rndis) check "$g/functions/rndis.usb0/os_desc/interface.rndis/sub_compatible_id" 5162001 ;;
  esac
  GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" stop
  [[ ! -e "$g" ]] || { echo "FAIL: stop left $g"; exit 1; }
done
# rpi-usb-gadget 1.1: its own gadget lets go of the controller, and ours joins its usb0
# bridge as the ECM port.
mkdir -p "$tmp/g/rpi-usb-gadget"; echo fe980000.usb > "$tmp/g/rpi-usb-gadget/UDC"; touch "$tmp/nm.conf"
RPI_GADGET_NM_CONF="$tmp/nm.conf" GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" start >/dev/null
check "$tmp/g/rpi-usb-gadget/UDC" ""
check "$tmp/g/sidecar/functions/ncm.usb0/ifname" usbecm0
GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" stop
rm -rf "$tmp/g/rpi-usb-gadget"
# Network only.
SIDECAR_GADGET_DRIVE=0 GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" start >/dev/null
[[ ! -e "$tmp/g/sidecar/functions/mass_storage.usb0" ]] || { echo "FAIL: drive present with SIDECAR_GADGET_DRIVE=0"; exit 1; }
GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" stop
# A failing drive build must not stop the network part.
rm -f "$tmp/drive.img"
SIDECAR_DRIVE_BUILDER=/bin/false GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" start >/dev/null 2>&1
check "$tmp/g/sidecar/UDC" fe980000.usb
GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" stop
# Real drive builder, if the tools are installed.
if command -v mkfs.fat >/dev/null && command -v mdir >/dev/null; then
  SIDECAR_CA_CERT=/nonexistent "$here/build-drive.sh" "$tmp/real.img" >/dev/null
  mdir -i "$tmp/real.img" :: | grep -q "Start Sidecar.html" || { echo "FAIL: start page missing from drive"; exit 1; }
  mdir -i "$tmp/real.img" :: | grep -q "Help.html" || { echo "FAIL: help page missing from drive"; exit 1; }
fi
if SIDECAR_GADGET_FUNCTION=bogus GADGET_ROOT="$tmp/g" UDC_DIR="$tmp/udc" "$here/sidecar-gadget.sh" start 2>/dev/null; then
  echo "FAIL: bogus function accepted"; exit 1
fi
echo "gadget dry run: ok"
