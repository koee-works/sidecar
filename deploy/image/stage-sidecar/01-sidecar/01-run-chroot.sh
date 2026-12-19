#!/bin/bash -e
# Runs inside the image.

# Tailscale from its official repository, for reaching home services.
curl -fsSL https://pkgs.tailscale.com/stable/debian/trixie.noarmor.gpg \
  -o /usr/share/keyrings/tailscale-archive-keyring.gpg
curl -fsSL https://pkgs.tailscale.com/stable/debian/trixie.tailscale-keyring.list \
  -o /etc/apt/sources.list.d/tailscale.list
apt-get update
apt-get install -y tailscale

systemd-sysusers /usr/lib/sysusers.d/authelia.conf

# USB networking: the Pi shows up as a network adapter on the host.
rpi-usb-gadget on || echo "warning: rpi-usb-gadget on failed in the build chroot; first boot retries"

# Per-device setup (secrets, configs) happens on first boot, never at build time.
systemctl enable sidecar-firstboot.service
