#!/bin/bash
# Sidecar first boot: per-device configuration that must never be baked into an image
# (Authelia secrets, rendered configs). Runs once, before Caddy and the Sidecar services.
set -euo pipefail

DONE=/var/lib/sidecar-firstboot.done
[[ -e "$DONE" ]] && exit 0

NEED_REBOOT=0
if ! systemctl is-enabled --quiet rpi-usb-gadget-ics.service 2>/dev/null; then
  # The build couldn't switch USB gadget mode on; do it now and reboot once. It may report
  # an error for the parts Sidecar's own gadget replaces (deploy/gadget/install-gadget.sh);
  # the USB controller overlay and the usb0 profiles are what count, and they need a reboot.
  rpi-usb-gadget on || echo "sidecar-firstboot: rpi-usb-gadget on reported an error"
  NEED_REBOOT=1
fi

/usr/local/share/sidecar/deploy/sidecar-configure --share /usr/local/share/sidecar/deploy

touch "$DONE"
if [[ $NEED_REBOOT -eq 1 ]]; then
  systemctl --no-block reboot
  exit 0
fi
# The services are ordered after this unit; start them without waiting on ourselves.
# Authelia stays off until browser setup creates the first account.
systemctl start --no-block sidecar-helper.service sidecar-web.service sidecar-portal.path caddy.service
systemctl start --no-block guacd.service 2>/dev/null || true
