#!/usr/bin/env bash
# Sidecar prototype installer for Raspberry Pi OS Lite 64-bit (Trixie) on a Pi 4.
#
# Run from a checkout of the repository, as your normal user with sudo:
#     sudo ./deploy/install.sh
#
# Safe to run again: it keeps existing secrets and users, and rebuilds and restarts the rest.
#
# Options:
#   --domain NAME       hostname suffix (default: 10.12.194.1.sslip.io, see docs/pi-setup.md)
#   --pi-ip ADDR        the Pi's USB address for the landing page (default: 10.12.194.1)
#   --user NAME         Sidecar sign-in name to create (default: your Linux user name)
#   --with-tailscale    also install Tailscale from its official package repository
#   --skip-gadget       don't install or enable USB gadget networking
#   --gadget KIND       stock (default): rpi-usb-gadget's g_ether, Windows needs Raspberry Pi's
#                       driver. sidecar: driver-free NCM gadget, see docs/host-connection.md
set -euo pipefail

# shellcheck source=deploy/versions.env
source "$(dirname "$0")/versions.env"

DOMAIN="10.12.194.1.sslip.io"
PI_IP="10.12.194.1"
SIGNIN_USER="${SUDO_USER:-}"
WITH_TAILSCALE=0
SKIP_GADGET=0
GADGET_KIND=stock

while [[ $# -gt 0 ]]; do
  case "$1" in
    --domain) DOMAIN="$2"; shift 2 ;;
    --pi-ip) PI_IP="$2"; shift 2 ;;
    --user) SIGNIN_USER="$2"; shift 2 ;;
    --with-tailscale) WITH_TAILSCALE=1; shift ;;
    --skip-gadget) SKIP_GADGET=1; shift ;;
    --gadget) GADGET_KIND="$2"; shift 2 ;;
    -h|--help) sed -n '2,19p' "$0"; exit 0 ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
done

REPO="$(cd "$(dirname "$0")/.." && pwd)"
DEPLOY="$REPO/deploy"
step() { printf '\n\033[1m==> %s\033[0m\n' "$*"; }
die() { echo "Error: $*" >&2; exit 1; }

[[ $EUID -eq 0 ]] || die "run with sudo: sudo ./deploy/install.sh"
[[ -n "${SUDO_USER:-}" && "$SUDO_USER" != root ]] || die "run with sudo from your normal user, not from a root shell"
[[ "$(uname -m)" == aarch64 ]] || die "this installer targets 64-bit Raspberry Pi OS (aarch64); found $(uname -m)"
[[ "$DOMAIN" =~ ^[a-z0-9.-]+$ ]] || die "--domain must be a plain hostname"
[[ "$PI_IP" =~ ^[0-9.]+$ ]] || die "--pi-ip must be an IPv4 address"
[[ "$SIGNIN_USER" =~ ^[a-z][a-z0-9_-]{0,31}$ ]] || die "--user must be lowercase letters, digits, - or _"

# ---------------------------------------------------------------------------
step "Installing packages"
apt-get update -q
apt-get install -y -q caddy curl ca-certificates build-essential pkg-config network-manager network-manager-openvpn nftables bluez

if [[ $SKIP_GADGET -eq 0 ]]; then
  step "Enabling USB gadget networking (rpi-usb-gadget)"
  if ! dpkg -s rpi-usb-gadget >/dev/null 2>&1; then
    apt-get install -y -q rpi-usb-gadget
    NEED_REBOOT=1
  fi
  rpi-usb-gadget on
fi

# Driver-free gadget (opt-in until tested on hardware). rpi-usb-gadget stays installed for its
# NetworkManager profiles and ICS watcher; only its g_ether module is replaced.
if [[ $SKIP_GADGET -eq 0 && "$GADGET_KIND" == sidecar ]]; then
  step "Installing the driver-free Sidecar USB gadget"
  apt-get install -y -q dosfstools mtools
  install -m 0755 "$DEPLOY/gadget/sidecar-gadget.sh" /usr/local/sbin/sidecar-gadget
  install -d -m 0755 /usr/local/share/sidecar/gadget/drive
  install -m 0755 "$DEPLOY/gadget/build-drive.sh" /usr/local/share/sidecar/gadget/
  install -m 0644 "$DEPLOY/gadget/drive/"* /usr/local/share/sidecar/gadget/drive/
  install -m 0644 "$DEPLOY/gadget/sidecar-gadget.service" "$DEPLOY/gadget/sidecar-gadget-drive.service" \
    "$DEPLOY/gadget/sidecar-gadget-drive.path" /etc/systemd/system/
  install -d -m 0755 /etc/sidecar
  [[ -f /etc/sidecar/gadget.env ]] || echo "SIDECAR_GADGET_FUNCTION=ncm" > /etc/sidecar/gadget.env
  echo "install g_ether /bin/true" > /etc/modprobe.d/sidecar-gadget.conf
  systemctl daemon-reload
  systemctl enable sidecar-gadget sidecar-gadget-drive.path
  NEED_REBOOT=1
elif [[ "$GADGET_KIND" == stock && -f /etc/systemd/system/sidecar-gadget.service ]]; then
  step "Switching back to the stock rpi-usb-gadget"
  systemctl disable sidecar-gadget sidecar-gadget-drive.path || true
  rm -f /etc/modprobe.d/sidecar-gadget.conf
  NEED_REBOOT=1
elif [[ "$GADGET_KIND" != stock && "$GADGET_KIND" != sidecar ]]; then
  die "--gadget must be stock or sidecar"
fi

if [[ $WITH_TAILSCALE -eq 1 ]] && ! command -v tailscale >/dev/null; then
  step "Installing Tailscale"
  # Tailscale's own installer adds its signed apt repository for this OS release.
  curl -fsSL https://tailscale.com/install.sh | sh
fi

# ---------------------------------------------------------------------------
step "Building Sidecar (first build on a Pi 4 takes several minutes)"
BUILD_HOME="$(getent passwd "$SUDO_USER" | cut -d: -f6)"
if ! sudo -u "$SUDO_USER" bash -lc 'command -v cargo' >/dev/null; then
  echo "Installing the Rust toolchain for $SUDO_USER (rustup, minimal profile)"
  sudo -u "$SUDO_USER" bash -c 'curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal'
fi
sudo -u "$SUDO_USER" bash -lc "source '$BUILD_HOME/.cargo/env' 2>/dev/null || true; cd '$REPO' && cargo build --release --locked"
install -m 0755 "$REPO/target/release/sidecar-helper" /usr/local/bin/sidecar-helper
install -m 0755 "$REPO/target/release/sidecar-web" /usr/local/bin/sidecar-web
install -m 0755 "$REPO/target/release/sidecar-portal" /usr/local/bin/sidecar-portal

step "Building guacd $GUACD_VERSION (remote desktop for the Remote page; a few minutes)"
if ! "$DEPLOY/guacd/build-guacd.sh" "$DEPLOY/versions.env" "$DEPLOY"; then
  echo "note: guacd didn't build, so remote desktop (RDP, VNC) is off; SSH still works"
fi

step "Installing Authelia $AUTHELIA_VERSION"
if [[ "$(/usr/local/bin/authelia --version 2>/dev/null || true)" != *"v$AUTHELIA_VERSION"* ]]; then
  tmp="$(mktemp -d)"
  curl -fsSL -o "$tmp/authelia.tgz" \
    "https://github.com/authelia/authelia/releases/download/v$AUTHELIA_VERSION/authelia-v$AUTHELIA_VERSION-linux-arm64.tar.gz"
  echo "$AUTHELIA_SHA256_ARM64  $tmp/authelia.tgz" | sha256sum -c -
  tar -xzf "$tmp/authelia.tgz" -C "$tmp"
  install -m 0755 "$tmp/authelia" /usr/local/bin/authelia
  sed 's#/usr/bin/authelia#/usr/local/bin/authelia#' "$tmp/authelia.service" > /etc/systemd/system/authelia.service
  install -m 0644 "$tmp/authelia.sysusers.conf" /usr/lib/sysusers.d/authelia.conf
  rm -rf "$tmp"
fi

step "Writing configuration"
"$DEPLOY/sidecar-configure" --domain "$DOMAIN" --pi-ip "$PI_IP" --share "$DEPLOY"

if [[ ! -s /etc/authelia/users.yml ]]; then
  step "Choose a password for Sidecar user '$SIGNIN_USER'"
  while :; do
    read -rs -p "Password (12+ characters): " pw1; echo
    read -rs -p "Again: " pw2; echo
    [[ "$pw1" == "$pw2" ]] || { echo "They don't match, try again."; continue; }
    [[ ${#pw1} -ge 12 ]] || { echo "Use at least 12 characters."; continue; }
    break
  done
  hash="$(/usr/local/bin/authelia crypto hash generate argon2 -i 3 -m 65536 -p 2 --password "$pw1" | sed -n 's/^Digest: //p')"
  unset pw1 pw2
  [[ "$hash" == '$argon2id$'* ]] || die "could not hash the password"
  cat > /etc/authelia/users.yml <<EOF
# Sidecar sign-in users. Add one with:
#   authelia crypto hash generate argon2 -i 3 -m 65536 -p 2
users:
  $SIGNIN_USER:
    displayname: '$SIGNIN_USER'
    password: '$hash'
    email: '$SIGNIN_USER@sidecar.invalid'
    groups: ['admins']
EOF
fi
chown authelia:authelia /etc/authelia/users.yml
chmod 0640 /etc/authelia/users.yml

sudo -u authelia env \
  AUTHELIA_SESSION_SECRET_FILE=/etc/authelia/secrets/session \
  AUTHELIA_STORAGE_ENCRYPTION_KEY_FILE=/etc/authelia/secrets/storage \
  AUTHELIA_IDENTITY_VALIDATION_RESET_PASSWORD_JWT_SECRET_FILE=/etc/authelia/secrets/jwt \
  /usr/local/bin/authelia validate-config --config /etc/authelia/configuration.yml

# ---------------------------------------------------------------------------
step "Starting services"
systemctl restart sidecar-helper sidecar-web authelia caddy
systemctl restart guacd 2>/dev/null || echo "note: guacd isn't running, so remote desktop (RDP, VNC) is off; SSH still works"
systemctl start sidecar-firewall.path sidecar-portal.path
systemctl reload NetworkManager || true
sleep 2
for s in sidecar-helper sidecar-web authelia caddy; do
  printf '  %-16s %s\n' "$s" "$(systemctl is-active "$s")"
done

cat <<EOF

Done.
  Landing page:  http://$PI_IP/
  Dashboard:     https://sidecar.$DOMAIN/
  Sign in as:    $SIGNIN_USER
EOF
if [[ ${NEED_REBOOT:-0} -eq 1 ]]; then
  echo
  echo "USB gadget networking was just enabled. Reboot now: sudo reboot"
fi
if command -v tailscale >/dev/null && [[ "$(tailscale status --json 2>/dev/null | grep -o '"BackendState": *"[A-Za-z]*"' || true)" != *Running* ]]; then
  echo
  echo "Tailscale is installed but not signed in. Run: sudo tailscale up"
fi
