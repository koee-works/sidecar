#!/usr/bin/env bash
# Updates an older image to a new version in an emulated Pi, the way a real card would, and
# checks that the new version is kept. Then installs a version that can't work, and checks that
# the Sidecar goes back by itself. Run by the Image workflow, so a release that existing
# Sidecars can't update to is never published.
#
#   sudo deploy/update/update-test.sh OLD_IMAGE.img[.xz] ROOTFS|NEW_IMAGE.img[.xz]
#
# Signs the updates with a throwaway key. Needs what emulate.sh, build-bundle.sh and
# update-card.sh need.
set -euo pipefail

OLD="$(realpath "${1:?usage: update-test.sh OLD_IMAGE NEW_IMAGE}")"
NEW="$(realpath "${2:?usage: update-test.sh OLD_IMAGE NEW_IMAGE}")"
HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=deploy/image/emulate.sh
source "$HERE/../image/emulate.sh"
LIMIT=2400   # for each start; emulation is slow, and so is its network
EMULATE_NET=1   # an old version may be missing Debian packages the new one needs

W="${UPDATE_TEST_DIR:-$(mktemp -d)}"
cleanup() {
  stop_emulator
  mountpoint -q "$W/root" && umount "$W/root"
  [[ -n "${UPDATE_TEST_DIR:-}" ]] || rm -rf "$W"
}
trap cleanup EXIT
fail() {
  echo "update-test: $1. Last console output:" >&2
  console_tail "$2" >&2
  exit 1
}
n=0
# start WHAT PATTERN: starts the Pi and waits for PATTERN
start() {
  n=$((n + 1))
  echo "update-test: start $n, after ${SECONDS}s: $1"
  boot "$W" "$W/$n.log" "$LIMIT" "$2|Kernel panic|emergency mode" || fail "timed out: $1" "$W/$n.log"
  tr '\r' '\n' < "$W/$n.log" | grep -a 'sidecar-update: ' | sed 's/^/    /' || true
  grep -aqE "$2" "$W/$n.log" || fail "failed: $1" "$W/$n.log"
}
RESTART='reboot: Restarting system'
# log_to_console UNIT [LINE]: on the mounted card, and another line for its [Service] section
log_to_console() {
  mkdir -p "$W/root/etc/systemd/system/$1.service.d"
  printf '[Service]\nStandardOutput=journal+console\nStandardError=journal+console\n%s\n' "${2:-}" \
    > "$W/root/etc/systemd/system/$1.service.d/test.conf"
}

[[ -f "$W/key.pem" ]] || openssl genpkey -algorithm ed25519 -out "$W/key.pem"
openssl pkey -in "$W/key.pem" -pubout -out "$W/key.pub"
[[ -d "$W/good" ]] || "$HERE/build-bundle.sh" "$NEW" "$W/good" "$W/key.pem"
GOOD="$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$W/good/sidecar-update.json")"

if [[ ! -f "$W/disk.img" ]]; then
  prepare_emulator "$OLD" "$W"
  mount_root "$W"
  log_to_console sidecar-firstboot
  umount "$W/root"
  # firstboot.sh restarts to try again if the USB link's network profile didn't get made.
  for try in 1 2 3; do
    start "first boot of the old version, try $try" "$RESTART"
    mount_root "$W"
    ready=0
    [[ -e "$W/root/var/lib/sidecar-firstboot.done" ]] && ready=1
    umount "$W/root"
    [[ $ready -eq 0 ]] || break
    echo "update-test: it restarted before it was set up. Last console output:"
    console_tail "$W/$n.log"
  done
  [[ $ready -eq 1 ]] || fail "the old version never finished its first boot" "$W/$n.log"
fi

# put_on_card BUNDLE: what the owner does, plus logs on the console and the throwaway key
put_on_card() {
  mount_root "$W"
  bash "$HERE/update-card.sh" --rootfs "$W/root" --from "$1" --key "$W/key.pub" > /dev/null
  cp "$W/key.pub" "$W/root/etc/sidecar-update-test.pub"
  local u
  for u in recover verify staged; do
    log_to_console "sidecar-update-$u" "Environment=SIDECAR_UPDATE_KEY_FILE=/etc/sidecar-update-test.pub"
  done
  umount "$W/root"
}
# expect_version VERSION: what's on the card, and that the owner's things are still there
expect_version() {
  mount_root "$W"
  local have ok=1
  have="$(cat "$W/root/usr/local/share/sidecar/VERSION")"
  [[ "$have" == "$1" ]] || { echo "update-test: the card has $have, not $1" >&2; ok=0; }
  [[ "$(cat "$W/root/var/lib/sidecar/keep-me" 2>/dev/null)" == "a note" ]] || { echo "update-test: the owner's data changed" >&2; ok=0; }
  grep -q tester "$W/root/etc/authelia/users.yml" || { echo "update-test: the account is gone" >&2; ok=0; }
  [[ ! -e "$W/root/var/lib/sidecar-update/trial.json" && ! -e "$W/root/var/lib/sidecar-update/backup" ]] \
    || { echo "update-test: the update isn't finished" >&2; ok=0; }
  cat "$W/root/var/lib/sidecar-update/status.json"; echo
  umount "$W/root"
  [[ $ok -eq 1 ]]
}

# A Sidecar in use: an account and some data.
mount_root "$W"
if [[ ! -s "$W/root/etc/authelia/users.yml" ]]; then
  # The password is "authelia", from Authelia's documentation.
  cat > "$W/root/etc/authelia/users.yml" <<'YML'
users:
  tester:
    displayname: 'tester'
    password: '$argon2id$v=19$m=65536,t=3,p=4$BpLnfgDsc2WD8F2q$o/vzA4myCqZZ36bUGsDY//8mKUYNZZaR0t4MFFSs+iM'
    email: 'tester@sidecar.invalid'
    groups: ['admins']
YML
  chown --reference="$W/root/etc/authelia/configuration.yml" "$W/root/etc/authelia/users.yml"
  chmod 0640 "$W/root/etc/authelia/users.yml"
  install -d "$W/root/var/lib/sidecar"
  echo "a note" > "$W/root/var/lib/sidecar/keep-me"
  # QEMU's network adapter has the USB ID of a computer-to-computer cable, for which
  # NetworkManager doesn't ask for an address by itself.
  install -m 0600 /dev/stdin "$W/root/etc/NetworkManager/system-connections/update-test.nmconnection" <<'NM'
[connection]
id=update-test
type=ethernet
interface-name=eth0
[ipv4]
method=auto
[ipv6]
method=disabled
NM
fi
umount "$W/root"

put_on_card "$W/good"
start "installs $GOOD" "$RESTART"
start "tries $GOOD" 'works; keeping it|putting .* back'
grep -aq 'works; keeping it' "$W/$n.log" || fail "$GOOD didn't pass its check" "$W/$n.log"
expect_version "$GOOD"

# The same version, but its web app can't start.
BAD="v999.0.0"
mkdir -p "$W/bad-root" "$W/bad"
tar -xJf "$W/good"/sidecar-update-v*.tar.xz -C "$W/bad-root"
echo "$BAD" > "$W/bad-root/usr/local/share/sidecar/VERSION"
printf '#!/bin/sh\nexit 1\n' > "$W/bad-root/usr/local/bin/sidecar-web"
"$HERE/build-bundle.sh" "$W/bad-root" "$W/bad" "$W/key.pem"

put_on_card "$W/bad"
start "is unplugged while installing $BAD" "sidecar-update: installing $BAD"
start "puts $GOOD back after losing power" "$RESTART"
expect_version "$GOOD"
put_on_card "$W/bad"
start "installs $BAD" "$RESTART"
start "tries $BAD and goes back" "$RESTART"
grep -aq "putting $GOOD back" "$W/$n.log" || fail "it restarted without going back" "$W/$n.log"
expect_version "$GOOD"
echo "update-test: ok after ${SECONDS}s"
