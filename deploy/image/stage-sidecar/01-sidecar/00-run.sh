#!/bin/bash -e
# Runs on the build host. files/ was filled by deploy/image/build.sh.
F="$(dirname "$0")/files"

install -m 0755 "$F"/bin/sidecar-{web,helper,portal,addons,update} "$F/bin/authelia" "${ROOTFS_DIR}/usr/local/bin/"
install -D -m 0644 "$F/authelia/authelia.service" "${ROOTFS_DIR}/etc/systemd/system/authelia.service"
install -D -m 0644 "$F/authelia/authelia.sysusers.conf" "${ROOTFS_DIR}/usr/lib/sysusers.d/authelia.conf"

# Templates and the configure script, used at first boot.
install -d "${ROOTFS_DIR}/usr/local/share/sidecar/deploy"
cp -r "$F/deploy/." "${ROOTFS_DIR}/usr/local/share/sidecar/deploy/"
chmod 0755 "${ROOTFS_DIR}/usr/local/share/sidecar/deploy/sidecar-configure"

# Boot checks (status LED, reset file, Linux user lock) run from the very first boot.
install -D -m 0755 "$F/deploy/boot/sidecar-boot" "${ROOTFS_DIR}/usr/local/lib/sidecar/sidecar-boot"
install -D -m 0755 "$F/deploy/boot/sidecar-led" "${ROOTFS_DIR}/usr/local/lib/sidecar/sidecar-led"
install -D -m 0644 "$F/deploy/systemd/sidecar-boot.service" "${ROOTFS_DIR}/etc/systemd/system/sidecar-boot.service"
# Marks a flashed Sidecar image (sidecar-boot only locks Linux users on these).
install -d "${ROOTFS_DIR}/etc/sidecar"
echo "Sidecar image. sidecar-boot keeps Sidecar's own account the only way in." > "${ROOTFS_DIR}/etc/sidecar/image"

install -D -m 0755 "$F/firstboot.sh" "${ROOTFS_DIR}/usr/local/lib/sidecar/firstboot.sh"
install -D -m 0755 "$F/firstboot-report.sh" "${ROOTFS_DIR}/usr/local/lib/sidecar/firstboot-report.sh"
install -D -m 0644 "$F/sidecar-firstboot.service" "${ROOTFS_DIR}/etc/systemd/system/sidecar-firstboot.service"
install -m 0644 "$F/packages" "${ROOTFS_DIR}/usr/local/share/sidecar/packages"
install -m 0644 "$F/VERSION" "${ROOTFS_DIR}/usr/local/share/sidecar/VERSION"

# Pi firmware starts Linux with memory limits off (cgroup_disable=memory). Turn them on, so a
# greedy add-on (or remote desktop session) can't take all of the Pi's memory.
CMDLINE="${ROOTFS_DIR}/boot/firmware/cmdline.txt"
grep -q 'cgroup_enable=memory' "$CMDLINE" || sed -i '1s/$/ cgroup_enable=memory/' "$CMDLINE"

# The USB mode switch, on the boot partition so any computer can edit it (sidecar-boot reads it).
install -m 0644 "$F/deploy/gadget/sidecar-usb.txt" "${ROOTFS_DIR}/boot/firmware/sidecar-usb.txt"
