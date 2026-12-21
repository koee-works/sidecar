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
# It can also show a small read-only "SIDECAR" drive with a start page and offline help
# (build-drive.sh), so the user knows where to go and has help even when networking fails.
#
# Usage: sidecar-gadget.sh start|stop|status|refresh-drive
# Settings (environment, or /etc/sidecar/gadget.env):
#   SIDECAR_GADGET_FUNCTION  ncm (default), rndis or ecm
#                              ncm:   Windows 10 2004+ and 11 (UsbNcm), Linux, macOS (to verify)
#                              rndis: older Windows 10 and Windows 11 (inbox RNDIS), Linux
#                              ecm:   macOS and Linux only; Windows needs a driver
#   SIDECAR_GADGET_DRIVE     1 (default) to show the SIDECAR drive, 0 for network only
#   SIDECAR_DRIVE_IMAGE      drive image (default /var/lib/sidecar-gadget/drive.img)
#   SIDECAR_DRIVE_BUILDER    build script (default /usr/local/share/sidecar/gadget/build-drive.sh)
#   SIDECAR_GADGET_IFNAME    name of the gadget's network interface. Default: usb0, or usbecm0
#                            where rpi-usb-gadget 1.1+ runs usb0 as a bridge over usbecm0 and
#                            usbrndis0 (found by its NetworkManager drop-in, RPI_GADGET_NM_CONF)
#   GADGET_ROOT, UDC_DIR     for tests: write the tree into a plain folder instead of configfs
set -euo pipefail

FUNCTION="${SIDECAR_GADGET_FUNCTION:-ncm}"
GADGET_ROOT="${GADGET_ROOT:-/sys/kernel/config/usb_gadget}"
UDC_DIR="${UDC_DIR:-/sys/class/udc}"
G="$GADGET_ROOT/sidecar"
DRIVE="${SIDECAR_GADGET_DRIVE:-1}"
DRIVE_IMAGE="${SIDECAR_DRIVE_IMAGE:-/var/lib/sidecar-gadget/drive.img}"
DRIVE_BUILDER="${SIDECAR_DRIVE_BUILDER:-/usr/local/share/sidecar/gadget/build-drive.sh}"
RPI_GADGET_NM_CONF="${RPI_GADGET_NM_CONF:-/usr/lib/NetworkManager/conf.d/90-rpi-usb-gadget.conf}"
IFNAME="${SIDECAR_GADGET_IFNAME:-}"
if [[ -z "$IFNAME" && -f "$RPI_GADGET_NM_CONF" ]]; then
  # rpi-usb-gadget 1.1 made usb0 a bridge with "USB Gadget (ECM port)" for usbecm0: become that
  # port, so its shared and client profiles keep working unchanged.
  IFNAME=usbecm0
fi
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
  # Only one gadget can hold the controller. rpi-usb-gadget 1.1 builds its own at boot (its
  # unit is masked where this gadget is installed); let go of any that got there first.
  local other
  for other in "$GADGET_ROOT"/*/UDC; do
    [[ -f "$other" && "$other" != "$G/UDC" ]] || continue
    [[ -n "$(cat "$other" 2>/dev/null)" ]] && w "$other" ""
  done

  mkdir -p "$G"
  w "$G/idVendor" "$VENDOR_ID"
  w "$G/idProduct" "$PRODUCT_ID"
  # Windows caches what it learned about a device per vendor ID, product ID and bcdDevice, so
  # each function gets its own bcdDevice: switching functions then needs no cache clearing.
  case "$FUNCTION" in
    ncm) w "$G/bcdDevice" 0x0101 ;;
    rndis) w "$G/bcdDevice" 0x0102 ;;
    ecm) w "$G/bcdDevice" 0x0103 ;;
  esac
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
  [[ -n "$IFNAME" ]] && w "$f/ifname" "$IFNAME"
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
  [[ "$DRIVE" == 1 ]] && add_drive "$c"

  local udc
  udc="$(ls "$UDC_DIR" 2>/dev/null | head -n1 || true)"
  [[ -n "$udc" ]] || die "no USB device controller found; is dtoverlay=dwc2 enabled?"
  w "$G/UDC" "$udc"
  echo "sidecar-gadget: $FUNCTION gadget bound to $udc"
}

# Read-only, removable USB disk next to the network adapter. Every OS mounts it with its own
# driver. Failures here never stop the network part.
add_drive() {
  local c="$1" m="$G/functions/mass_storage.usb0"
  if [[ ! -f "$DRIVE_IMAGE" ]]; then
    mkdir -p "$(dirname "$DRIVE_IMAGE")"
    "$DRIVE_BUILDER" "$DRIVE_IMAGE" || { echo "sidecar-gadget: drive image not built, skipping the drive" >&2; return 0; }
  fi
  mkdir -p "$m"
  w "$m/stall" 1
  mkdir -p "$m/lun.0"
  w "$m/lun.0/removable" 1
  w "$m/lun.0/ro" 1
  w "$m/lun.0/cdrom" 0
  w "$m/lun.0/nofua" 1
  [[ $DRY -eq 1 || -e "$m/lun.0/inquiry_string" ]] && w "$m/lun.0/inquiry_string" "Sidecar Start Drive"
  w "$m/lun.0/file" "$DRIVE_IMAGE"
  ln -s "$m" "$c/"
}

# Rebuild the drive (new address, new CA certificate) and swap it in without unbinding the
# network: the host sees the disk ejected and reinserted.
refresh_drive() {
  mkdir -p "$(dirname "$DRIVE_IMAGE")"
  "$DRIVE_BUILDER" "$DRIVE_IMAGE"
  local lun="$G/functions/mass_storage.usb0/lun.0"
  [[ -d "$lun" ]] || return 0
  [[ -e "$lun/forced_eject" ]] && { w "$lun/forced_eject" 1 2>/dev/null || true; }
  w "$lun/file" "$DRIVE_IMAGE"
}

stop() {
  [[ -e "$G" ]] || return 0
  [[ -f "$G/UDC" ]] && { w "$G/UDC" "" 2>/dev/null || true; }
  # configfs needs removal in reverse order of creation; rmdir, never rm -r.
  rm -f "$G"/os_desc/c.1 "$G"/configs/c.1/*.usb0
  for d in "$G"/configs/c.1/strings/0x409 "$G"/configs/c.1 \
           "$G"/functions/*/os_desc/interface.* "$G"/functions/mass_storage.usb0/lun.[1-9] \
           "$G"/functions/* "$G"/strings/0x409; do
    [[ -d "$d" ]] || continue
    if [[ $DRY -eq 1 ]]; then rm -rf "$d"; else rmdir "$d"; fi
  done
  if [[ $DRY -eq 1 ]]; then rm -rf "$G"; else rmdir "$G"; fi
}

status() {
  [[ -e "$G" ]] || { echo "not configured"; return 1; }
  local udc; udc="$(cat "$G/UDC" 2>/dev/null || true)"
  echo "functions: $(ls "$G/functions" 2>/dev/null | tr '\n' ' ')"
  echo "udc:      ${udc:-unbound}"
  [[ -n "$udc" && -r "$UDC_DIR/$udc/state" ]] && echo "state:    $(cat "$UDC_DIR/$udc/state")"
  return 0
}

case "${1:-}" in
  start) start ;;
  stop) stop ;;
  status) status ;;
  refresh-drive) refresh_drive ;;
  *) echo "usage: $0 start|stop|status|refresh-drive" >&2; exit 2 ;;
esac
