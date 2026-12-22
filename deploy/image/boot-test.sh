#!/usr/bin/env bash
# Boots a built image in an emulated Pi and checks that first boot finishes and Sidecar's setup
# page answers. Run by the Image workflow, so an image that can't start is never released.
#
#   sudo deploy/image/boot-test.sh IMAGE.img[.xz]
#
# Needs root (loop mounts) and: qemu-system-arm device-tree-compiler mtools xz-utils python3.
# Works on a copy. What the emulated Pi can't show is listed in emulate.sh.
set -euo pipefail

IMG="$(realpath "${1:?usage: boot-test.sh IMAGE.img[.xz]}")"
FIRST_BOOT_LIMIT=1200   # emulation is slow: a real Pi takes about two minutes for both
SECOND_BOOT_LIMIT=900

# shellcheck source=deploy/image/emulate.sh
source "$(dirname "$0")/emulate.sh"

W="$(mktemp -d)"
cleanup() {
  stop_emulator
  mountpoint -q "$W/root" && umount "$W/root"
  rm -rf "$W"
}
trap cleanup EXIT
prepare_emulator "$IMG" "$W"

# The only thing added to the copy: a service that reports to the serial console.
mount_root "$W"
cat > "$W/root/usr/local/bin/boot-test-probe" <<'PROBE'
#!/bin/bash
N=sidecar.10.12.194.1.sslip.io
code() { curl -sk -m 10 -o /dev/null -w '%{http_code}' --resolve "$N:443:127.0.0.1" "$@"; }
while sleep 5; do
  if systemctl is-failed --quiet sidecar-firstboot; then
    journalctl -b --no-pager -u sidecar-firstboot | tail -n 30
    ls -l /boot/firmware/sidecar-problem.txt
    echo "BOOT-TEST: FAIL first boot failed"
    exit
  fi
  [[ -e /var/lib/sidecar-firstboot.done ]] || continue
  s="helper=$(systemctl is-active sidecar-helper) web=$(systemctl is-active sidecar-web)"
  s+=" caddy=$(systemctl is-active caddy) guacd=$(systemctl is-active guacd)"
  s+=" guacd-restarts=$(systemctl show -p NRestarts --value guacd)"
  s+=" radio=$(systemctl show -p Result --value sidecar-radio),$(systemctl is-enabled sidecar-radio)"
  s+=" icons=$(code "https://$N/assets/icons.svg")"
  s+=" ping=$(curl -s -m 10 -H 'Host: 10.12.194.1' http://127.0.0.1/sidecar-ping)"
  s+=" dashboard=$(code "https://$N/") setup=$(code "https://$N/setup")"
  echo "BOOT-TEST: $s"
  if [[ "$s" == "helper=active web=active caddy=active guacd=active guacd-restarts=0 radio=success,enabled icons=200 ping=ok dashboard=302 setup=200" ]]; then
    echo "BOOT-TEST: PASS"
    exit
  fi
done
PROBE
chmod 0755 "$W/root/usr/local/bin/boot-test-probe"
cat > "$W/root/etc/systemd/system/boot-test.service" <<'UNIT'
[Service]
ExecStart=/usr/local/bin/boot-test-probe
StandardOutput=journal+console
StandardError=journal+console
UNIT
ln -s ../boot-test.service "$W/root/etc/systemd/system/multi-user.target.wants/boot-test.service"
umount "$W/root"

fail() {
  echo "boot-test: $1. Last console output:" >&2
  console_tail "$2" >&2
  exit 1
}

echo "boot-test: first boot (sets up this device, then restarts)"
boot "$W" "$W/1.log" "$FIRST_BOOT_LIMIT" 'BOOT-TEST: (PASS|FAIL)|reboot: Restarting system|Kernel panic' \
  || fail "first boot timed out" "$W/1.log"
grep -aqE 'BOOT-TEST: FAIL|Kernel panic' "$W/1.log" && fail "first boot failed" "$W/1.log"

echo "boot-test: second boot, after ${SECONDS}s"
boot "$W" "$W/2.log" "$SECOND_BOOT_LIMIT" 'BOOT-TEST: (PASS|FAIL)|Kernel panic' \
  || fail "Sidecar didn't come up" "$W/2.log"
grep -aq 'BOOT-TEST: PASS' "$W/2.log" || fail "Sidecar didn't come up" "$W/2.log"
grep -a 'BOOT-TEST:' "$W/2.log" | tail -n 2
echo "boot-test: ok after ${SECONDS}s"
