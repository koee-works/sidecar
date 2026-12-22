#!/bin/bash
# Builds and installs guacd (Apache Guacamole's proxy daemon) with RDP and VNC support only,
# for the Remote page. Debian has no guacd package since bullseye, so the image build and
# install.sh both run this. Needs root and the network; takes a few minutes on a Pi 4.
#
#   build-guacd.sh <versions.env> <deploy dir>
#
# Installs /usr/local/sbin/guacd and its libraries under /usr/local/lib, the guacd system
# user, and guacd.service (localhost only, sandboxed). Safe to run again: skips the build when
# the pinned version is already installed.
set -euo pipefail
VERSIONS="$(realpath "$1")"
DEPLOY="$(realpath "$2")"
# shellcheck source=/dev/null
source "$VERSIONS"
: "${GUACD_VERSION:?}" "${GUACD_SHA256:?}"

install_unit() {
  install -m 0644 "$DEPLOY/guacd/guacd.sysusers.conf" /usr/lib/sysusers.d/guacd.conf
  systemd-sysusers /usr/lib/sysusers.d/guacd.conf
  install -m 0644 "$DEPLOY/systemd/guacd.service" /etc/systemd/system/guacd.service
}

# The build id covers the version and Sidecar's patches, so changing either rebuilds.
build_id="$GUACD_VERSION $(cat "$DEPLOY"/guacd/patches/*.patch | sha256sum | cut -c1-16)"
marker=/usr/local/lib/guacd-sidecar-build
if [[ -x /usr/local/sbin/guacd && "$(cat "$marker" 2>/dev/null)" == "$build_id" ]]; then
  echo "guacd $build_id is already installed"
  install_unit
  exit 0
fi

# Build dependencies. The -dev packages pull in the runtime libraries guacd needs; only the
# -dev packages are removed afterwards, and the libraries are marked to stay.
DEV_PKGS=(libcairo2-dev libjpeg-dev libpng-dev uuid-dev freerdp3-dev libvncserver-dev libssl-dev libwebp-dev)
apt-get install -y -q build-essential pkg-config libtool-bin patch "${DEV_PKGS[@]}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
tarball="$work/guacamole-server.tar.gz"
curl -fsSL -o "$tarball" \
  "https://archive.apache.org/dist/guacamole/$GUACD_VERSION/source/guacamole-server-$GUACD_VERSION.tar.gz"
echo "$GUACD_SHA256  $tarball" | sha256sum -c -
tar -xzf "$tarball" -C "$work"
cd "$work/guacamole-server-$GUACD_VERSION"

# Fixes taken from guacamole-server's main branch until a release has them. 0001: FreeRDP
# 3.31+ crashes in gdi_init_ex() when guacd 1.6.0 starts its display too early.
for p in "$DEPLOY"/guacd/patches/*.patch; do
  patch -p1 --forward < "$p"
done

# Only what the Remote page uses: RDP and VNC. No SSH/telnet/Kubernetes (Sidecar does SSH
# itself), no audio, no video tools.
# Newer FreeRDP 3 releases deprecate calls guacd 1.6.0 still makes; guacd builds with
# -Werror, so let deprecation warnings stay warnings.
./configure --prefix=/usr/local CFLAGS="-O2 -Wno-error=deprecated-declarations" \
  --with-rdp --with-vnc --with-webp --with-ssl \
  --without-ssh --without-telnet --without-pango --without-terminal \
  --without-pulse --without-vorbis --without-websockets --disable-kubernetes \
  --disable-guacenc --disable-guaclog \
  --without-libavcodec --without-libavformat --without-libavutil --without-libswscale \
  --disable-static
make -j"$(nproc)"
make install
ldconfig

# Every plugin must load: a missing library would only show up when someone connects.
for f in /usr/local/sbin/guacd /usr/local/lib/libguac-client-rdp.so /usr/local/lib/libguac-client-vnc.so; do
  [[ -e "$f" ]] || { echo "build-guacd: $f is missing" >&2; exit 1; }
  if ldd "$f" | grep -q "not found"; then
    ldd "$f" >&2
    echo "build-guacd: $f has unresolved libraries" >&2
    exit 1
  fi
done

# The runtime libraries came in as dependencies of the -dev packages. Mark them as wanted, or
# the next autoremove (the image build's export step runs one) takes them away.
for f in /usr/local/sbin/guacd /usr/local/lib/libguac-client-{rdp,vnc}.so; do
  ldd "$f" | awk '$3 ~ "^/" { print $3 }'
done | sort -u | grep -v '^/usr/local/' | xargs -r realpath | xargs -r dpkg -S | cut -d: -f1 \
  | sort -u > /usr/local/lib/guacd-sidecar-packages
xargs -r apt-mark manual < /usr/local/lib/guacd-sidecar-packages

apt-get purge -y -q "${DEV_PKGS[@]}"
install_unit
echo "$build_id" > "$marker"
/usr/local/sbin/guacd -v
