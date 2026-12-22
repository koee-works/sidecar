#!/bin/bash
# Sidecar first boot: per-device configuration that must never be baked into an image
# (Authelia secrets, rendered configs). Runs once, before Caddy and the Sidecar services.
set -euo pipefail

DONE=/var/lib/sidecar-firstboot.done
[[ -e "$DONE" ]] && exit 0

NEED_REBOOT=0
# rpi-usb-gadget's profile for the USB link (the Pi at 10.12.194.1, handing the host an
# address). Version 1.0 creates it with nmcli and hides failures, so check the keyfile itself.
shared_profile() {
  grep -lsxF 'id=USB Gadget (shared)' /etc/NetworkManager/system-connections/*.nmconnection >/dev/null
}
nm_up() {
  local i
  for i in $(seq 30); do
    [[ "$(nmcli -t -f RUNNING general 2>/dev/null)" == running ]] && return 0
    sleep 1
  done
  return 1
}
if ! systemctl is-enabled --quiet rpi-usb-gadget-ics.service 2>/dev/null || ! shared_profile; then
  # The build couldn't switch USB gadget mode on (no NetworkManager in the chroot); do it now
  # and reboot once. It may report an error for the parts Sidecar's own gadget replaces
  # (deploy/gadget/install-gadget.sh); the USB controller overlay and the usb0 profiles are
  # what count. This unit runs after NetworkManager, but wait for it to answer anyway.
  nm_up || echo "sidecar-firstboot: NetworkManager isn't answering yet"
  # -f: on a board missing from its list (Pi 400, Compute Module 4) it asks "continue? (y/n)"
  # and, with nobody to answer, asks forever.
  rpi-usb-gadget on -f </dev/null || echo "sidecar-firstboot: rpi-usb-gadget on reported an error"
  NEED_REBOOT=1
fi
PROFILE_OK=1
if ! shared_profile; then
  # Without it the host gets no address and http://10.12.194.1/ never answers. Leave the
  # done marker unwritten and restart to try again, at most three times.
  TRIES=/var/lib/sidecar-firstboot.tries
  n=$(( $(cat "$TRIES" 2>/dev/null || echo 0) + 1 ))
  echo "$n" > "$TRIES"
  echo "sidecar-firstboot: the 'USB Gadget (shared)' profile is missing (try $n of 3)" >&2
  PROFILE_OK=0
  if (( n < 3 )); then
    systemctl --no-block reboot
    exit 0
  fi
fi

/usr/local/share/sidecar/deploy/sidecar-configure --share /usr/local/share/sidecar/deploy

[[ $PROFILE_OK -eq 1 ]] && touch "$DONE"
if [[ $NEED_REBOOT -eq 1 && $PROFILE_OK -eq 1 ]]; then
  systemctl --no-block reboot
  exit 0
fi
# The services are ordered after this unit; start them without waiting on ourselves.
# Authelia stays off until browser setup creates the first account.
systemctl start --no-block sidecar-radio.service sidecar-helper.service sidecar-web.service sidecar-portal.path sidecar-addons.service caddy.service
systemctl start --no-block guacd.service 2>/dev/null || true
