# Runs a Sidecar image in an emulated Pi. Sourced by boot-test.sh, and by the update tests and
# tools in deploy/update. Needs root (loop mounts) and: qemu-system-arm device-tree-compiler
# mtools xz-utils python3.
#
# QEMU has no Pi 4 with an SD card here, so it's a Pi 3 that calls itself a Pi 4. Not covered:
# the USB link, the green light, Wi-Fi and Bluetooth.
# shellcheck shell=bash

QEMU=""

# unpack_image IMAGE[.xz] TO
unpack_image() {
  case "$1" in
    *.xz) xz -dc -T0 "$1" > "$2" ;;
    *) cp --sparse=always "$1" "$2" ;;
  esac
}

# partition_offset DISK NUMBER: where a partition starts, in bytes
partition_offset() {
  python3 -I - "$1" "$2" <<'PY'
import struct, sys
mbr = open(sys.argv[1], "rb").read(512)
print(struct.unpack_from("<I", mbr, 446 + 16 * (int(sys.argv[2]) - 1) + 8)[0] * 512)
PY
}

# prepare_emulator IMAGE[.xz] DIR: a working copy (DIR/disk.img) and what QEMU boots it with
prepare_emulator() {
  local d="$2"
  unpack_image "$1" "$d/disk.img"
  truncate -s 8G "$d/disk.img"   # the emulated SD card must be a power of two
  mcopy -i "$d/disk.img@@$(partition_offset "$d/disk.img" 1)" \
    ::kernel8.img ::initramfs8 ::bcm2710-rpi-3-b.dtb "$d/"
  zcat < "$d/kernel8.img" > "$d/Image"
  # The Bluetooth node claims the only serial port QEMU offers.
  fdtput -r "$d/bcm2710-rpi-3-b.dtb" /soc/serial@7e201000/bluetooth
  fdtput -t s "$d/bcm2710-rpi-3-b.dtb" / model "Raspberry Pi 4 Model B Rev 1.5"
}

# mount_root DIR: DIR/disk.img's system partition on DIR/root
mount_root() {
  mkdir -p "$1/root"
  mount -o "loop,offset=$(partition_offset "$1/disk.img" 2)" "$1/disk.img" "$1/root"
}

# stop_emulator: pulls the plug
stop_emulator() {
  [[ -n "$QEMU" ]] || return 0
  kill "$QEMU" 2>/dev/null || true
  wait "$QEMU" 2>/dev/null || true
  QEMU=""
}

# boot DIR LOG LIMIT PATTERN: runs the Pi until PATTERN shows up on its console, then stops it.
# DIR/usb.img, if there is one, is a USB stick in it. EMULATE_NET=1 gives it internet (wired).
#
# Now and then Linux's driver for the emulated Pi 3's SD card crashes (bcm2835_finish_data). A
# Pi 4 has another controller and driver, so that says nothing about the image: the same start
# is tried again, from the card as it was. Any other crash counts.
boot() {
  local try
  cp --sparse=always "$1/disk.img" "$1/before.img"
  for try in 1 2 3; do
    if boot_once "$@"; then rm -f "$1/before.img"; return 0; fi
    grep -aq 'pc : bcm2835_finish_data' "$2" || break
    [[ $try -lt 3 ]] || break
    echo "emulate: the emulated SD card's driver crashed; trying this start again"
    mv "$2" "$2.crash$try"
    cp --sparse=always "$1/before.img" "$1/disk.img"
  done
  rm -f "$1/before.img"
  return 1
}

boot_once() {
  # Read again for every start: the first one grows the system partition to fill the card
  # ("resize"), gives the card a new ID, and writes both down there.
  local args
  args="$(mtype -i "$1/disk.img@@$(partition_offset "$1/disk.img" 1)" ::cmdline.txt \
    | tr -d '\r\n' | sed 's/console=[^ ]* *//g')"
  local usb=()
  [[ -f "$1/usb.img" ]] && usb+=(-drive "file=$1/usb.img,if=none,id=usb,format=raw" -device usb-storage,drive=usb,removable=on)
  # A Raspberry Pi MAC address: Linux calls the adapter eth0, not usb0 (the link to the computer).
  [[ "${EMULATE_NET:-0}" -eq 1 ]] && usb+=(-netdev user,id=net -device usb-net,netdev=net,mac=b8:27:eb:12:34:56)
  # Without the blacklist the emulated watchdog resets the Pi in the initramfs. It also means
  # the Pi can't restart itself, so each boot is started from here.
  qemu-system-aarch64 -M raspi3b -m 1G -smp 4 -display none -monitor none \
    -kernel "$1/Image" -initrd "$1/initramfs8" -dtb "$1/bcm2710-rpi-3-b.dtb" \
    -append "console=ttyAMA1,115200 $args loglevel=4 initcall_blacklist=bcm2835_wdt_driver_init" \
    -drive "file=$1/disk.img,if=sd,format=raw" "${usb[@]}" -serial "file:$2" &
  QEMU=$!
  local end=$((SECONDS + $3)) ok=1
  while (( SECONDS < end )) && kill -0 "$QEMU" 2>/dev/null; do
    if grep -aq 'pc : bcm2835_finish_data' "$2" 2>/dev/null; then break; fi
    if grep -aqE "$4" "$2" 2>/dev/null; then ok=0; break; fi
    sleep 1
  done
  stop_emulator
  return $ok
}

# console_tail LOG: the readable end of a console log
console_tail() { tr '\r' '\n' < "$1" | grep -av 'Job .*running' | tail -n 60; }
