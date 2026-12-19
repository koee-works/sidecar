#!/usr/bin/env bash
# Sidecar USB gadget: makes the Pi a USB network adapter that Windows 10/11 can use with its
# built-in driver, so the host needs no driver install and no admin rights.
#
# rpi-usb-gadget uses the g_ether module, whose RNDIS function Windows only binds after
# installing Raspberry Pi's driver. This script builds the same kind of gadget through
# configfs instead, and adds Microsoft OS descriptors: they tell Windows which of its own
# drivers to load (UsbNcm for NCM, the inbox RNDIS driver for RNDIS).
#
# The network interface is still called usb0, so rpi-usb-gadget's NetworkManager profiles
# (shared and client modes) and its ICS watcher keep working unchanged.
#
# Usage: sidecar-gadget.sh start|stop|status
# Settings (environment, or /etc/sidecar/gadget.env):
#   SIDECAR_GADGET_FUNCTION  ncm (default), rndis or ecm
#                              ncm:   Windows 10 2004+ and 11 (UsbNcm), Linux, macOS (to verify)
#                              rndis: older Windows 10 and Windows 11 (inbox RNDIS), Linux
#                              ecm:   macOS and Linux only; Windows needs a driver
#   GADGET_ROOT, UDC_DIR     for tests: write the tree into a plain folder instead of configfs
set -euo pipefail

FUNCTION="${SIDECAR_GADGET_FUNCTION:-ncm}"
GADGET_ROOT="${GADGET_ROOT:-/sys/kernel/config/usb_gadget}"
UDC_DIR="${UDC_DIR:-/sys/class/udc}"
G="$GADGET_ROOT/sidecar"
DRY=0
[[ "$GADGET_ROOT" == /sys/kernel/config/* ]] || DRY=1

# Linux Foundation "Multifunction Composite Gadget" IDs. Fine for a prototype; a product
# needs its own vendor and product ID.
VENDOR_ID=0x1d6b
PRODUCT_ID=0x0104

die() { echo "sidecar-gadget: $*" >&2; exit 1; }
w() { printf '%s\n' "$2" > "$1"; }

serial() {
  local s=""
  [[ -r /proc/device-tree/serial-number ]] && s="$(tr -d '\0' < /proc/device-tree/serial-number)"
  [[ -n "$s" ]] || s="$(cat /etc/machine-id 2>/dev/null || echo 0000000000000000)"
  printf '%s' "${s: -16}"
}

# Stable, locally administered MAC addresses derived from the serial, so the host keeps the
# same adapter (and its settings, such as Internet Connection Sharing) across reboots.
mac() {
  local h
  h="$(printf '%s-%s' "$(serial)" "$1" | sha256sum | cut -c1-10)"
  printf '02:%s:%s:%s:%s:%s' "${h:0:2}" "${h:2:2}" "${h:4:2}" "${h:6:2}" "${h:8:2}"
}

start() {
  case "$FUNCTION" in ncm|rndis|ecm) ;; *) die "SIDECAR_GADGET_FUNCTION must be ncm, rndis or ecm" ;; esac
  if [[ $DRY -eq 0 ]]; then
    [[ $EUID -eq 0 ]] || die "run as root"
    if lsmod | grep -q '^g_ether'; then
      modprobe -r g_ether || die "g_ether (rpi-usb-gadget) is in use; disable it first"
    fi
    modprobe libcomposite
    mountpoint -q /sys/kernel/config || mount -t configfs none /sys/kernel/config
  fi
  [[ -e "$G" ]] && stop

  mkdir -p "$G"
  w "$G/idVendor" "$VENDOR_ID"
  w "$G/idProduct" "$PRODUCT_ID"
  w "$G/bcdDevice" 0x0100
  w "$G/bcdUSB" 0x0200
  # Composite device with an Interface Association Descriptor, as Windows expects.
  w "$G/bDeviceClass" 0xEF
  w "$G/bDeviceSubClass" 0x02
  w "$G/bDeviceProtocol" 0x01

  mkdir -p "$G/strings/0x409"
  w "$G/strings/0x409/manufacturer" "Sidecar"
  w "$G/strings/0x409/product" "Sidecar USB link"
  w "$G/strings/0x409/serialnumber" "$(serial)"

  # Microsoft OS descriptors: Windows asks for these on first plug-in and loads the driver
  # named by the function's compatible ID. Windows caches the answer per vendor/product/
  # bcdDevice, so bump bcdDevice when changing functions during testing.
  mkdir -p "$G/os_desc"
  w "$G/os_desc/use" 1
  w "$G/os_desc/b_vendor_code" 0xcd
  w "$G/os_desc/qw_sign" MSFT100

  local f="$G/functions/$FUNCTION.usb0"
  mkdir -p "$f"
  w "$f/host_addr" "$(mac host)"
  w "$f/dev_addr" "$(mac dev)"
  case "$FUNCTION" in
    ncm)
      mkdir -p "$f/os_desc/interface.ncm"
      w "$f/os_desc/interface.ncm/compatible_id" WINNCM
      ;;
    rndis)
      mkdir -p "$f/os_desc/interface.rndis"
      w "$f/os_desc/interface.rndis/compatible_id" RNDIS
      w "$f/os_desc/interface.rndis/sub_compatible_id" 5162001
      ;;
  esac

  local c="$G/configs/c.1"
  mkdir -p "$c/strings/0x409"
  w "$c/strings/0x409/configuration" "Sidecar network ($FUNCTION)"
  # USB 2 maximum. A Pi 4 draws more than this; see docs/host-connection.md on power.
  w "$c/MaxPower" 500
  w "$c/bmAttributes" 0x80
  ln -s "$f" "$c/"
  ln -s "$c" "$G/os_desc/"

  local udc
  udc="$(ls "$UDC_DIR" 2>/dev/null | head -n1 || true)"
  [[ -n "$udc" ]] || die "no USB device controller found; is dtoverlay=dwc2 enabled?"
  w "$G/UDC" "$udc"
  echo "sidecar-gadget: $FUNCTION gadget bound to $udc"
}

stop() {
  [[ -e "$G" ]] || return 0
  [[ -f "$G/UDC" ]] && { w "$G/UDC" "" 2>/dev/null || true; }
  # configfs needs removal in reverse order of creation; rmdir, never rm -r.
  rm -f "$G"/os_desc/c.1 "$G"/configs/c.1/*.usb0
  for d in "$G"/configs/c.1/strings/0x409 "$G"/configs/c.1 \
           "$G"/functions/*/os_desc/interface.* "$G"/functions/* "$G"/strings/0x409; do
    [[ -d "$d" ]] || continue
    if [[ $DRY -eq 1 ]]; then rm -rf "$d"; else rmdir "$d"; fi
  done
  if [[ $DRY -eq 1 ]]; then rm -rf "$G"; else rmdir "$G"; fi
}

status() {
  [[ -e "$G" ]] || { echo "not configured"; return 1; }
  local udc; udc="$(cat "$G/UDC" 2>/dev/null || true)"
  echo "function: $(basename "$(ls -d "$G"/functions/* 2>/dev/null | head -n1)")"
  echo "udc:      ${udc:-unbound}"
  [[ -n "$udc" && -r "$UDC_DIR/$udc/state" ]] && echo "state:    $(cat "$UDC_DIR/$udc/state")"
  return 0
}

case "${1:-}" in
  start) start ;;
  stop) stop ;;
  status) status ;;
  *) echo "usage: $0 start|stop|status" >&2; exit 2 ;;
esac
