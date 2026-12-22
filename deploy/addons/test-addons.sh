#!/usr/bin/env bash
# End-to-end test of the add-on manager with the real Music add-on: install, encryption,
# firewall, lock, unlock, remove. Needs root on a throwaway machine with systemd, Podman, Caddy
# and nftables (CI, or a virtual machine): it creates accounts and changes /etc/caddy.
#
#   sudo ADDONS_TEST=throwaway-machine deploy/addons/test-addons.sh path/to/sidecar-addons
set -euo pipefail
[[ "${ADDONS_TEST:-}" == throwaway-machine ]] || { echo "Only for throwaway machines; see the top of this file." >&2; exit 2; }
BIN="${1:?path to the sidecar-addons program}"
HERE="$(cd "$(dirname "$0")" && pwd)"
SOCK=/run/sidecar-addons/addons.sock
DATA=/var/lib/sidecar-addons/data/music
PORT=8200
KEY=$(printf '0a%.0s' {1..32})
CADDYFILE="${CADDYFILE:-}"

step() { echo; echo "== $* ($(date +%T))"; }
fail() { echo "FAIL: $*" >&2; show; exit 1; }
show() {
  journalctl --no-pager -n 40 -u sidecar-addons -u sidecar-addon-music -u sidecar-addon-music-download || true
}
ask() {
  python3 - "$SOCK" "$1" <<'PY'
import socket, sys
s = socket.socket(socket.AF_UNIX); s.settimeout(150); s.connect(sys.argv[1])
s.sendall(sys.argv[2].encode() + b"\n")
print(s.makefile().readline().strip())
PY
}
want() { local got; got=$(ask "$1"); [[ "$got" == *"$2"* ]] || fail "asked $1, got $got"; }
state() {
  ask '{"action":"list"}' | python3 -c 'import json,sys
a = json.load(sys.stdin)["addons"][0]; print(a["state"], a["error"] or "")'
}
wait_for() { # wait_for STATE SECONDS
  local now=""
  for ((i = 0; i < $2; i += 2)); do
    now=$(state)
    [[ "$now" == "$1"* ]] && return
    [[ "$now" == failed* ]] && fail "$now"
    sleep 2
  done
  fail "still '$now' after $2 s, wanted $1"
}
page() { curl -s -o /dev/null -m 10 -w '%{http_code}' -H 'Remote-User: tester' "http://127.0.0.1:$PORT/$1" || true; }
# Runs a command inside the container, as the add-on would.
inside() {
  ( cd / && setpriv --reuid=sc-music --regid=sc-music --init-groups env -i PATH="$PATH" \
      HOME=/var/lib/sidecar-addons/images/music XDG_RUNTIME_DIR="/run/user/$(id -u sc-music)" podman --cgroup-manager=cgroupfs exec sidecar-addon-music "$@" )
}

step "Start the manager"
id sidecar >/dev/null 2>&1 || useradd --system --user-group --shell /usr/sbin/nologin sidecar
if [[ -n "$CADDYFILE" ]]; then
  install -d /etc/caddy/addons
  install -m 0644 "$CADDYFILE" /etc/caddy/Caddyfile
  systemctl restart caddy
fi
# As on a Sidecar: the real unit, with its sandbox.
install -m 0755 "$BIN" /usr/local/bin/sidecar-addons
mkdir -p /etc/sidecar
echo "SIDECAR_DOMAIN=10.12.194.1.sslip.io" > /etc/sidecar/host.env
install -d -m 0755 /etc/caddy/addons /var/lib/sidecar-addons/data
install -m 0644 "$HERE/../systemd/sidecar-addons.service" /etc/systemd/system/
systemctl daemon-reload
systemctl restart sidecar-addons
trap 'systemctl stop sidecar-addons' EXIT
for _ in {1..50}; do [[ -S "$SOCK" ]] && break; sleep 0.2; done
[[ "$(state)" == available* ]] || fail "Music isn't on offer: $(state)"
want '{"action":"install","id":"music"}' "unlock the vault first"

step "Install Music"
want "{\"action\":\"unlock\",\"key\":\"$KEY\"}" done
want '{"action":"install","id":"music"}' done
wait_for running 900
[[ "$(page app/)" == 200 ]] || fail "Music's page answered $(page app/)"

step "It runs without privileges, and its folder is encrypted"
pid=$(pgrep -f '/app/navidrome' | tail -1)
[[ "$(awk '/^Uid/ {print $2}' "/proc/$pid/status")" -ge 100 ]] || fail "Music runs as root"
[[ "$(awk '/^CapEff/ {print $2}' "/proc/$pid/status")" == 0000000000000000 ]] || fail "Music has privileges"
[[ "$(awk '/^NoNewPrivs/ {print $2}' "/proc/$pid/status")" == 1 ]] || fail "Music could gain privileges"
[[ "$(stat -c '%U:%G %a' "$DATA")" == "sidecar:sc-music 750" ]] || fail "wrong owner: $(stat -c '%U:%G %a' "$DATA")"
[[ "$(stat -c '%U %a' "$DATA/folders/Music")" == "sidecar 755" ]] || fail "wrong owner of the Music folder"

step "A song put in the folder shows up; Music can't change it"
python3 - "$DATA/folders/Music/Test tone.wav" <<'PY'
import math, struct, sys, wave
w = wave.open(sys.argv[1], "wb"); w.setnchannels(1); w.setsampwidth(2); w.setframerate(8000)
w.writeframes(b"".join(struct.pack("<h", int(9000 * math.sin(i / 3))) for i in range(16000)))
PY
chown sidecar:sidecar "$DATA/folders/Music/Test tone.wav"
inside ls /music | grep -q "Test tone.wav" || fail "Music can't see the song"
! inside touch /music/planted 2>/dev/null || fail "Music can write to its folder"
! inside touch /planted 2>/dev/null || fail "Music can write to its own program"

step "Music reaches nothing: not the internet, not the Sidecar"
address=$(ip -4 -o addr show scope global | awk '{sub("/.*", "", $4); print $4; exit}')
python3 -m http.server 8099 --bind "$address" >/dev/null 2>&1 &
server=$!
sleep 1
curl -s -m 5 -o /dev/null "http://$address:8099/" || fail "the test server isn't up"
! inside wget -q -T 4 -O /dev/null "http://$address:8099/" 2>/dev/null || fail "Music reached the Sidecar"
! inside wget -q -T 4 -O /dev/null http://1.1.1.1/ 2>/dev/null || fail "Music reached the internet"
# The same account outside a container is refused too, so an escape gains nothing.
! ( cd / && setpriv --reuid=sc-music --regid=sc-music --clear-groups curl -s -m 5 -o /dev/null "http://$address:8099/" ) ||
  fail "the add-on's account reached the Sidecar"
kill $server

step "Its page has a site of its own at the front door"
grep -q '^music.apps.10.12.194.1.sslip.io {' /etc/caddy/addons/music.caddy || fail "no site for Music"
if [[ -n "$CADDYFILE" ]]; then
  code=$(curl -sk -o /dev/null -m 20 -w '%{http_code}' --resolve music.apps.10.12.194.1.sslip.io:443:127.0.0.1 \
    https://music.apps.10.12.194.1.sslip.io/app/)
  # Authelia isn't running here, so nobody gets in.
  [[ "$code" == 503 ]] || fail "the front door answered $code without a sign-in"
fi

step "Restarting the manager doesn't leave Music running without the vault"
systemctl stop sidecar-addons
# As if a Sidecar update had brought a newer Music: it moves to that build by itself.
sed -i 's/@sha256:[0-9a-f]*/@sha256:'"$(printf '0%.0s' {1..64})"'/' /var/lib/sidecar-addons/state.json
systemctl start sidecar-addons
for _ in {1..50}; do [[ -S "$SOCK" ]] && break; sleep 0.2; done
[[ "$(page app/)" == 000 ]] || fail "Music runs although nobody said the vault is open"
want "{\"action\":\"unlock\",\"key\":\"$KEY\"}" done
wait_for running 300
grep -q '"image": ".*@sha256:0000' /var/lib/sidecar-addons/state.json && fail "Music wasn't updated"

step "Lock: Music stops and its folder is unreadable"
want '{"action":"lock"}' done
[[ "$(page app/)" == 000 ]] || fail "Music still answers after locking"
! ls "$DATA" | grep -qx folders || fail "names are readable after locking"
! cat "$DATA/folders/Music/Test tone.wav" >/dev/null 2>&1 || fail "the song is readable after locking"
[[ "$(state)" == stopped* ]] || fail "state is $(state)"

step "The wrong key doesn't open it; the right one does"
want "{\"action\":\"unlock\",\"key\":\"$(printf '0b%.0s' {1..32})\"}" done
for _ in {1..30}; do [[ "$(state)" == failed* ]] && break; sleep 1; done
[[ "$(state)" == *"different vault"* ]] || fail "state is $(state)"
want '{"action":"lock"}' done
want "{\"action\":\"unlock\",\"key\":\"$KEY\"}" done
wait_for running 300
[[ -f "$DATA/folders/Music/Test tone.wav" ]] || fail "the song is gone"

step "Remove, keeping the data, then remove everything"
want '{"action":"remove","id":"music","delete_data":false}' done
[[ -f "$DATA/folders/Music/Test tone.wav" || -d "$DATA" ]] || fail "the data is gone"
[[ ! -e /var/lib/sidecar-addons/images/music && ! -e /etc/caddy/addons/music.caddy ]] || fail "parts of Music are left"
want '{"action":"remove","id":"music","delete_data":true}' done
[[ ! -e "$DATA" ]] || fail "the data is still there"
! getent passwd sc-music >/dev/null || fail "Music's account is still there"
[[ "$(state)" == available* ]] || fail "state is $(state)"

echo; echo "All add-on checks passed."
