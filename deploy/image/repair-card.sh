#!/bin/bash
# Repairs a Sidecar card written with v0.4.1, without writing it again: turns on Wi-Fi and
# Bluetooth and brings the dashboard's icons back. The account, notes and files stay.
# v0.4.2 and later don't need it.
#
# On a Linux computer, with Sidecar shut down and its card plugged in and both of its drives
# (bootfs and rootfs) open:
#
#   sudo bash repair-card.sh COUNTRY [BOOTFS ROOTFS]
#
# COUNTRY is the two-letter code of the country you're in, such as US.
# Safe to run again. The old cmdline.txt and Caddyfile are kept with ".before-repair" added.
set -euo pipefail

die() { echo "repair-card: $*" >&2; exit 1; }
COUNTRY="${1:-}"
[[ "$COUNTRY" =~ ^[A-Z]{2}$ ]] || die "say which country you're in, for example: sudo bash repair-card.sh US"
[[ $EUID -eq 0 ]] || die "run it with sudo"

mounted() { findmnt -rn -o TARGET -S "LABEL=$1" 2>/dev/null | head -n 1; }
BOOT="${2:-$(mounted bootfs)}"
ROOT="${3:-$(mounted rootfs)}"
[[ -n "$BOOT" && -n "$ROOT" ]] || die "open both of the card's drives (bootfs and rootfs) in the file manager first"
ROOT="$(realpath "$ROOT")"
[[ "$ROOT" != / ]] || die "that's this computer's own disk, not the card"
[[ -f "$ROOT/etc/sidecar/image" && -f "$BOOT/cmdline.txt" ]] || die "$ROOT and $BOOT aren't a Sidecar card"

keep() { [[ -e "$1.before-repair" ]] || cp "$1" "$1.before-repair"; }

# Wi-Fi: its country, then NetworkManager's switch.
keep "$BOOT/cmdline.txt"
sed -i -E "s/[[:space:]]*cfg80211\.ieee80211_regdom=[^[:space:]]*//g; 1s/[[:space:]]*\$/ cfg80211.ieee80211_regdom=$COUNTRY/" "$BOOT/cmdline.txt"
printf '[main]\nWirelessEnabled=true\n' > "$ROOT/var/lib/NetworkManager/NetworkManager.state"

# Both radios: the block Linux remembers for each (1 = blocked) and puts back at every start.
for f in "$ROOT"/var/lib/systemd/rfkill/*:bluetooth "$ROOT"/var/lib/systemd/rfkill/*:wlan; do
  [[ -f "$f" ]] && echo 0 > "$f"
done

# Icons: only the app icons are open without sign-in, so icons.svg gets the sign-in it needs.
CADDY="$ROOT/etc/caddy/Caddyfile"
if grep -q '/assets/icon\*' "$CADDY" 2>/dev/null; then
  keep "$CADDY"
  sed -i 's#/assets/icon\*#/assets/icon.svg /assets/icon-*#' "$CADDY"
fi

sync
echo "Done: Wi-Fi ($COUNTRY), Bluetooth and the icons are repaired."
echo "Eject both drives, put the card back in the Pi and plug it in."
