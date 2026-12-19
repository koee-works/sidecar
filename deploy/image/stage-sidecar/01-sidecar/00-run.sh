#!/bin/bash -e
# Runs on the build host. files/ was filled by deploy/image/build.sh.
F="$(dirname "$0")/files"

install -m 0755 "$F/bin/sidecar-web" "$F/bin/sidecar-helper" "$F/bin/authelia" "${ROOTFS_DIR}/usr/local/bin/"
install -D -m 0644 "$F/authelia/authelia.service" "${ROOTFS_DIR}/etc/systemd/system/authelia.service"
install -D -m 0644 "$F/authelia/authelia.sysusers.conf" "${ROOTFS_DIR}/usr/lib/sysusers.d/authelia.conf"

# Templates and the configure script, used at first boot.
install -d "${ROOTFS_DIR}/usr/local/share/sidecar/deploy"
cp -r "$F/deploy/." "${ROOTFS_DIR}/usr/local/share/sidecar/deploy/"
chmod 0755 "${ROOTFS_DIR}/usr/local/share/sidecar/deploy/sidecar-configure"

install -D -m 0755 "$F/firstboot.sh" "${ROOTFS_DIR}/usr/local/lib/sidecar/firstboot.sh"
install -D -m 0644 "$F/sidecar-firstboot.service" "${ROOTFS_DIR}/etc/systemd/system/sidecar-firstboot.service"
