#!/usr/bin/env bash
# Checks that the installed Caddy accepts the Caddyfile Sidecar generates. Run in CI and in the
# image build: Debian ships Caddy 2.6.2, which lacks some newer syntax, and a config it rejects
# stops first boot.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
sed -e 's/__DOMAIN__/10.12.194.1.sslip.io/g' -e 's/__PI_IP__/10.12.194.1/g' \
  "$HERE/Caddyfile.tmpl" > "$tmp/Caddyfile"
caddy version
HOME="$tmp" caddy validate --config "$tmp/Caddyfile" --adapter caddyfile
