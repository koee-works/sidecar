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

# Remote desktop engine for the Remote page (Debian has no guacd package since bullseye).
/usr/local/share/sidecar/deploy/guacd/build-guacd.sh \
  /usr/local/share/sidecar/deploy/versions.env /usr/local/share/sidecar/deploy

# What this version needs from Debian, for Sidecars that update to it (docs/updates.md).
cat /usr/local/lib/guacd-sidecar-packages >> /usr/local/share/sidecar/packages

# First boot stops if the image's own Caddy rejects the config, so find out here instead.
/usr/local/share/sidecar/deploy/caddy/test-caddyfile.sh

# USB networking: the Pi shows up as a network adapter on the host. rpi-usb-gadget sets up the
# USB controller and the NetworkManager profiles for usb0.
rpi-usb-gadget on || echo "warning: rpi-usb-gadget on failed in the build chroot; first boot retries"
# The gadget itself is Sidecar's: Windows 10/11 use it with their built-in driver (NCM), plus a
# read-only SIDECAR drive with a start page and offline help. sidecar-usb.txt on the boot
# partition switches modes, back to rpi-usb-gadget's own gadget too.
/usr/local/share/sidecar/deploy/gadget/install-gadget.sh ncm

# The Linux user's build-time password was random and thrown away; lock it for good.
usermod -p '*' sidecar-admin

# Per-device setup (secrets, configs) happens on first boot, never at build time.
systemctl enable sidecar-boot.service sidecar-firstboot.service
