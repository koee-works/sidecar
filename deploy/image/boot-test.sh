#!/usr/bin/env bash
# Boots a built image in an emulated Pi and checks that first boot finishes and Sidecar's setup
# page answers. Run by the Image workflow, so an image that can't start is never released.
#
#   sudo deploy/image/boot-test.sh IMAGE.img[.xz]
#
# Needs root (loop mounts) and: qemu-system-arm device-tree-compiler mtools xz-utils python3.
# Works on a copy. QEMU has no Pi 4 with an SD card here, so it uses a Pi 3 that calls itself a
# Pi 4. Not covered: the USB link, the green light, Wi-Fi and Bluetooth.
set -euo pipefail

IMG="$(realpath "${1:?usage: boot-test.sh IMAGE.img[.xz]}")"
FIRST_BOOT_LIMIT=1200   # emulation is slow: a real Pi takes about two minutes for both
SECOND_BOOT_LIMIT=900

W="$(mktemp -d)"
QEMU=""
cleanup() {
  [[ -n "$QEMU" ]] && kill "$QEMU" 2>/dev/null
  mountpoint -q "$W/root" && umount "$W/root"
  rm -rf "$W"
}
trap cleanup EXIT

case "$IMG" in
  *.xz) xz -dc "$IMG" > "$W/disk.img" ;;
  *) cp --sparse=always "$IMG" "$W/disk.img" ;;
esac
truncate -s 8G "$W/disk.img"   # the emulated SD card must be a power of two

read -r BOOT_AT ROOT_AT < <(python3 -I - "$W/disk.img" <<'PY'
import struct, sys
mbr = open(sys.argv[1], "rb").read(512)
print(*[struct.unpack_from("<I", mbr, 446 + 16 * i + 8)[0] * 512 for i in (0, 1)])
PY
)
mcopy -i "$W/disk.img@@$BOOT_AT" ::cmdline.txt ::kernel8.img ::initramfs8 ::bcm2710-rpi-3-b.dtb "$W/"
zcat < "$W/kernel8.img" > "$W/Image"
# The Bluetooth node claims the only serial port QEMU offers.
fdtput -r "$W/bcm2710-rpi-3-b.dtb" /soc/serial@7e201000/bluetooth
fdtput -t s "$W/bcm2710-rpi-3-b.dtb" / model "Raspberry Pi 4 Model B Rev 1.5"
ROOT_ARG="$(grep -o 'root=[^ ]*' "$W/cmdline.txt")"

# The only thing added to the copy: a service that reports to the serial console.
mkdir "$W/root"
mount -o "loop,offset=$ROOT_AT" "$W/disk.img" "$W/root"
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

# boot LOG LIMIT PATTERN: runs the Pi until PATTERN shows up on its console.
boot() {
  # Without the blacklist the emulated watchdog resets the Pi in the initramfs. It also means
  # the Pi can't restart itself, so each boot is started from here.
  qemu-system-aarch64 -M raspi3b -m 1G -smp 4 -display none -monitor none \
    -kernel "$W/Image" -initrd "$W/initramfs8" -dtb "$W/bcm2710-rpi-3-b.dtb" \
    -append "console=ttyAMA1,115200 $ROOT_ARG rootfstype=ext4 fsck.repair=yes rootwait loglevel=4 initcall_blacklist=bcm2835_wdt_driver_init" \
    -drive "file=$W/disk.img,if=sd,format=raw" -serial "file:$1" &
  QEMU=$!
  local end=$((SECONDS + $2)) ok=1
  while (( SECONDS < end )) && kill -0 "$QEMU" 2>/dev/null; do
    if grep -aqE "$3" "$1" 2>/dev/null; then ok=0; break; fi
    sleep 5
  done
  kill "$QEMU" 2>/dev/null || true
  wait "$QEMU" 2>/dev/null || true
  QEMU=""
  return $ok
}
fail() {
  echo "boot-test: $1. Last console output:" >&2
  tr '\r' '\n' < "$2" | grep -av 'Job .*running' | tail -n 60 >&2
  exit 1
}

echo "boot-test: first boot (sets up this device, then restarts)"
boot "$W/1.log" "$FIRST_BOOT_LIMIT" 'BOOT-TEST: (PASS|FAIL)|reboot: Restarting system|Kernel panic' \
  || fail "first boot timed out" "$W/1.log"
grep -aqE 'BOOT-TEST: FAIL|Kernel panic' "$W/1.log" && fail "first boot failed" "$W/1.log"

echo "boot-test: second boot, after ${SECONDS}s"
boot "$W/2.log" "$SECOND_BOOT_LIMIT" 'BOOT-TEST: (PASS|FAIL)|Kernel panic' \
  || fail "Sidecar didn't come up" "$W/2.log"
grep -aq 'BOOT-TEST: PASS' "$W/2.log" || fail "Sidecar didn't come up" "$W/2.log"
grep -a 'BOOT-TEST:' "$W/2.log" | tail -n 2
echo "boot-test: ok after ${SECONDS}s"
