#!/usr/bin/env bash
# Boots a built image in an emulated Pi and checks that first boot finishes and Sidecar's setup
# page answers. Run by the Image workflow, so an image that can't start is never released.
#
#   sudo deploy/image/boot-test.sh IMAGE.img[.xz]
#
# Needs root (loop mounts) and: qemu-system-arm device-tree-compiler mtools xz-utils python3
# fdisk dosfstools exfatprogs ntfs-3g e2fsprogs.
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

# A USB stick with one partition per format Files can open, each holding hello.txt (except
# exFAT: nothing here can put a file on one without mounting it).
truncate -s 260M "$W/usb.img"
sfdisk -q "$W/usb.img" <<'PARTS'
label: dos
start=1MiB, size=64MiB, type=c
start=65MiB, size=64MiB, type=7
start=129MiB, size=64MiB, type=7
start=193MiB, size=64MiB, type=83
PARTS
echo "hello from usb" > "$W/hello.txt"
mkdir "$W/ext4"
cp "$W/hello.txt" "$W/ext4/"
for n in 1 2 3 4; do truncate -s 64M "$W/usb$n"; done
mkfs.vfat -F 32 -n STICK "$W/usb1" >/dev/null
mcopy -i "$W/usb1" "$W/hello.txt" ::hello.txt
mkfs.exfat -q "$W/usb2" >/dev/null
mkntfs -Q -q -F "$W/usb3" >/dev/null 2>&1
ntfscp -q "$W/usb3" "$W/hello.txt" hello.txt
# As a Linux desktop leaves it: everything belongs to its first user, some of it private.
chown -R 1000:1000 "$W/ext4"
chmod 0600 "$W/ext4/hello.txt"
mke2fs -q -t ext4 -d "$W/ext4" -E root_owner=1000:1000 "$W/usb4"
for n in 1 2 3 4; do
  dd if="$W/usb$n" of="$W/usb.img" bs=1M seek=$((1 + (n - 1) * 64)) conv=notrunc,sparse status=none
done

# The only thing added to the copy: a service that reports to the serial console.
mkdir "$W/root"
mount -o "loop,offset=$ROOT_AT" "$W/disk.img" "$W/root"
cat > "$W/root/usr/local/bin/boot-test-probe" <<'PROBE'
#!/bin/bash
N=sidecar.10.12.194.1.sslip.io
code() { curl -sk -m 10 -o /dev/null -w '%{http_code}' --resolve "$N:443:127.0.0.1" "$@"; }
# usb: asks the helper to open the USB stick's partitions, and uses them the way sidecar-web
# does: as its user, from inside its sandbox. Writes to each, also after sidecar-web restarts
# with the drives open, then ejects the stick and checks that everything is on it.
usb() {
  python3 -I - <<'PY'
import json, os, socket, subprocess, time
def ask(**req):
    s = socket.socket(socket.AF_UNIX)
    s.connect("/run/sidecar/helper.sock")
    s.sendall(json.dumps(req).encode() + b"\n")
    return json.loads(s.makefile().readline())
def web(script, *args):
    pid = subprocess.check_output(["systemctl", "show", "-p", "MainPID", "--value", "sidecar-web"], text=True).strip()
    return subprocess.run(["nsenter", "-t", pid, "-m", "setpriv", "--reuid=sidecar", "--regid=sidecar", "--clear-groups",
                           "--bounding-set=-all", "sh", "-c", script, "sh", *args], capture_output=True, text=True)
drives = ask(action="usb_drives").get("drives", [])
problems = {d["id"]: [] for d in drives}
def check(d, what, ok):
    if not ok:
        problems[d["id"]].append(what)
def open_all():
    for d in drives:
        r = ask(action="usb_drive_open", id=d["id"])
        check(d, "open " + str(r), r["result"] == "done")
def each(what, script, want=""):
    for d in drives:
        r = web(script, "/run/sidecar-usb/" + d["id"])
        check(d, what + " " + repr((r.stdout, r.stderr)), r.returncode == 0 and r.stdout == want)
open_all()
each("write", 'echo one > "$1/one.txt"')
subprocess.run(["systemctl", "restart", "sidecar-web"], check=True)
time.sleep(2)
each("write after restart", 'echo two > "$1/two.txt"')
if drives:
    r = ask(action="usb_drive_eject", id=drives[0]["id"])
    check(drives[0], "eject " + str(r), r["result"] == "done" and not os.listdir("/run/sidecar-usb"))
open_all()
each("read back", 'cat "$1/one.txt" "$1/two.txt"', "one\ntwo\n")
for d in drives:
    if d["filesystem"] != "exfat":
        r = web('cat "$1/hello.txt"', "/run/sidecar-usb/" + d["id"])
        check(d, "hello " + repr(r.stderr), r.stdout == "hello from usb\n")
print(",".join(d["filesystem"] + ":" + ("; ".join(problems[d["id"]]) or "ok") for d in drives) or "none")
PY
}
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
  s+=" addons=$(systemctl is-active sidecar-addons)"
  s+=" ping=$(curl -s -m 10 -H 'Host: 10.12.194.1' http://127.0.0.1/sidecar-ping)"
  s+=" dashboard=$(code "https://$N/") setup=$(code "https://$N/setup")"
  s+=" usb=$(usb 2>&1 | tail -n 1)"
  echo "BOOT-TEST: $s"
  if [[ "$s" == "helper=active web=active caddy=active guacd=active guacd-restarts=0 radio=success,enabled icons=200 addons=active ping=ok dashboard=302 setup=200 usb=vfat:ok,exfat:ok,ntfs:ok,ext4:ok" ]]; then
    # Unplug the stick: systemd must close all of it by itself.
    echo 1 > /sys/block/sda/device/delete
    for _ in {1..10}; do [[ -z "$(ls -A /run/sidecar-usb)" ]] && break; sleep 1; done
    if [[ -n "$(ls -A /run/sidecar-usb)" ]] || grep -q /run/sidecar-usb/ /proc/self/mountinfo; then
      echo "BOOT-TEST: FAIL the USB stick is still open after unplugging it: $(ls -A /run/sidecar-usb | tr '\n' ' ')"
      exit
    fi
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
    -drive "file=$W/disk.img,if=sd,format=raw" \
    -drive "file=$W/usb.img,if=none,id=usb,format=raw" -device usb-storage,drive=usb,removable=on -serial "file:$1" &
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
