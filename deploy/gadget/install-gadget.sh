#!/usr/bin/env bash
# Installs Sidecar's USB gadget, or switches between USB modes. Shared by deploy/install.sh,
# the image build (in its chroot) and sidecar-boot (the sidecar-usb.txt switch on the boot
# partition).
#
#   install-gadget.sh MODE
#
#   ncm    Sidecar's driver-free gadget, NCM (default): Windows 10 2004+ and 11, macOS, Linux
#   rndis  Sidecar's driver-free gadget, RNDIS: older Windows 10
#   ecm    Sidecar's driver-free gadget, CDC-ECM: macOS and Linux only
#   stock  Raspberry Pi's own rpi-usb-gadget
#
# Files come from the folder this script is in (deploy/gadget in the repository, or the copy
# under /usr/local/share/sidecar/gadget on the device). It starts and stops nothing: a switch
# between stock and Sidecar's gadget takes effect at the next boot; a function change takes
# effect when sidecar-gadget.service next starts. rpi-usb-gadget stays installed either way:
# its NetworkManager profiles and ICS watcher run the usb0 link in both modes.
set -euo pipefail

MODE="${1:?usage: install-gadget.sh ncm|rndis|ecm|stock}"
SRC="$(cd "$(dirname "$0")" && pwd)"
SHARE=/usr/local/share/sidecar/gadget
ENV_FILE=/etc/sidecar/gadget.env
MODPROBE=/etc/modprobe.d/sidecar-gadget.conf
UNITS=/etc/systemd/system

die() { echo "install-gadget: $*" >&2; exit 1; }
[[ $EUID -eq 0 ]] || die "run as root"

# KEY=VALUE in the gadget settings file, keeping any other settings in it.
set_env() {
  install -d -m 0755 "$(dirname "$ENV_FILE")"
  touch "$ENV_FILE"
  if grep -q "^$1=" "$ENV_FILE"; then
    sed -i "s|^$1=.*|$1=$2|" "$ENV_FILE"
  else
    echo "$1=$2" >> "$ENV_FILE"
  fi
}

case "$MODE" in
  ncm|rndis|ecm)
    if [[ "$SRC" != "$SHARE" ]]; then
      for f in sidecar-gadget.sh build-drive.sh install-gadget.sh sidecar-gadget.service \
               sidecar-gadget-drive.service sidecar-gadget-drive.path drive/README.txt; do
        [[ -f "$SRC/$f" ]] || die "missing $SRC/$f"
      done
      install -d -m 0755 "$SHARE/drive" "$UNITS"
      install -m 0755 "$SRC/sidecar-gadget.sh" "$SRC/build-drive.sh" "$SRC/install-gadget.sh" "$SHARE/"
      install -m 0644 "$SRC/drive/"* "$SHARE/drive/"
      install -m 0644 "$SRC/sidecar-gadget.service" "$SRC/sidecar-gadget-drive.service" \
        "$SRC/sidecar-gadget-drive.path" "$UNITS/"
    fi
    install -m 0755 "$SHARE/sidecar-gadget.sh" /usr/local/sbin/sidecar-gadget
    set_env SIDECAR_GADGET_FUNCTION "$MODE"
    # rpi-usb-gadget 1.0 loads g_ether at boot; 1.1 builds its own configfs gadget from
    # rpi-usb-gadget.service. Either would hold the USB controller first.
    install -d "$(dirname "$MODPROBE")" "$UNITS"
    echo "install g_ether /bin/true" > "$MODPROBE"
    ln -sfn /dev/null "$UNITS/rpi-usb-gadget.service"
    systemctl daemon-reload 2>/dev/null || true
    systemctl enable sidecar-gadget.service sidecar-gadget-drive.path >/dev/null
    echo "install-gadget: Sidecar's driver-free USB gadget ($MODE)"
    ;;
  stock)
    systemctl disable sidecar-gadget.service sidecar-gadget-drive.path >/dev/null 2>&1 || true
    rm -f "$MODPROBE"
    [[ "$(readlink "$UNITS/rpi-usb-gadget.service" 2>/dev/null)" == /dev/null ]] && rm -f "$UNITS/rpi-usb-gadget.service"
    systemctl daemon-reload 2>/dev/null || true
    echo "install-gadget: Raspberry Pi's rpi-usb-gadget"
    ;;
  *) die "mode must be ncm, rndis, ecm or stock" ;;
esac
