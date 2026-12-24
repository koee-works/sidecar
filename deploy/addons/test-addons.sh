#!/usr/bin/env bash
# End-to-end test of the add-on manager with the real Navidrome add-on, whose id is `music`
# (install, encryption, firewall, lock, unlock, remove), and with one from a file (review, install, update), then the other add-ons of the catalog. Needs root on
# a throwaway machine with systemd, Podman, Caddy and nftables (CI, or a virtual machine): it creates accounts and changes /etc/caddy.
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
  journalctl --no-pager -n 60 -u sidecar-addons -u 'sidecar-addon-*' || true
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
state() { # state [ID]
  ask '{"action":"list"}' | python3 -c 'import json,sys
a = [a for a in json.load(sys.stdin)["addons"] if a["id"] == sys.argv[1]]
print(a[0]["state"], a[0]["version"], a[0]["error"] or "") if a else print("gone")' "${1:-music}"
}
wait_for() { # wait_for STATE SECONDS [ID]
  local now=""
  for ((i = 0; i < $2; i += 2)); do
    now=$(state "${3:-music}")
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
[[ "$(state)" == available* ]] || fail "Navidrome isn't on offer: $(state)"
want '{"action":"install","id":"music"}' "unlock the vault first"

step "Install Navidrome"
want "{\"action\":\"unlock\",\"key\":\"$KEY\"}" done
want '{"action":"install","id":"music"}' done
wait_for running 900
[[ "$(page app/)" == 200 ]] || fail "Navidrome's page answered $(page app/)"

step "It runs without privileges, and its folder is encrypted"
pid=$(pgrep -f '/app/navidrome' | tail -1)
[[ "$(awk '/^Uid/ {print $2}' "/proc/$pid/status")" -ge 100 ]] || fail "Navidrome runs as root"
[[ "$(awk '/^CapEff/ {print $2}' "/proc/$pid/status")" == 0000000000000000 ]] || fail "Navidrome has privileges"
[[ "$(awk '/^NoNewPrivs/ {print $2}' "/proc/$pid/status")" == 1 ]] || fail "Navidrome could gain privileges"
[[ "$(stat -c '%U:%G %a' "$DATA")" == "sidecar:sc-music 750" ]] || fail "wrong owner: $(stat -c '%U:%G %a' "$DATA")"
[[ "$(stat -c '%U %a' "$DATA/folders/Music")" == "sidecar 755" ]] || fail "wrong owner of the Music folder"

step "A song put in the folder shows up; Navidrome can't change it"
python3 - "$DATA/folders/Music/Test tone.wav" <<'PY'
import math, struct, sys, wave
w = wave.open(sys.argv[1], "wb"); w.setnchannels(1); w.setsampwidth(2); w.setframerate(8000)
w.writeframes(b"".join(struct.pack("<h", int(9000 * math.sin(i / 3))) for i in range(16000)))
PY
chown sidecar:sidecar "$DATA/folders/Music/Test tone.wav"
inside ls /music | grep -q "Test tone.wav" || fail "Navidrome can't see the song"
! inside touch /music/planted 2>/dev/null || fail "Navidrome can write to its folder"
! inside touch /planted 2>/dev/null || fail "Navidrome can write to its own program"

step "Navidrome reaches nothing: not the internet, not the Sidecar"
address=$(ip -4 -o addr show scope global | awk '{sub("/.*", "", $4); print $4; exit}')
python3 -m http.server 8099 --bind "$address" >/dev/null 2>&1 &
server=$!
sleep 1
curl -s -m 5 -o /dev/null "http://$address:8099/" || fail "the test server isn't up"
! inside wget -q -T 4 -O /dev/null "http://$address:8099/" 2>/dev/null || fail "Navidrome reached the Sidecar"
! inside wget -q -T 4 -O /dev/null http://1.1.1.1/ 2>/dev/null || fail "Navidrome reached the internet"
# The same account outside a container is refused too, so an escape gains nothing.
! ( cd / && setpriv --reuid=sc-music --regid=sc-music --clear-groups curl -s -m 5 -o /dev/null "http://$address:8099/" ) ||
  fail "the add-on's account reached the Sidecar"
kill $server

step "Its page has a site of its own at the front door"
grep -q '^music.apps.10.12.194.1.sslip.io {' /etc/caddy/addons/music.caddy || fail "no site for Navidrome"
if [[ -n "$CADDYFILE" ]]; then
  code=$(curl -sk -o /dev/null -m 20 -w '%{http_code}' --resolve music.apps.10.12.194.1.sslip.io:443:127.0.0.1 \
    https://music.apps.10.12.194.1.sslip.io/app/)
  # Authelia isn't running here, so nobody gets in.
  [[ "$code" == 503 ]] || fail "the front door answered $code without a sign-in"
fi

step "Restarting the manager doesn't leave Navidrome running without the vault"
systemctl stop sidecar-addons
# As if a Sidecar update had brought a newer Navidrome: it moves to that build by itself.
sed -i 's/@sha256:[0-9a-f]*/@sha256:'"$(printf '0%.0s' {1..64})"'/' /var/lib/sidecar-addons/state.json
systemctl start sidecar-addons
for _ in {1..50}; do [[ -S "$SOCK" ]] && break; sleep 0.2; done
[[ "$(page app/)" == 000 ]] || fail "Navidrome runs although nobody said the vault is open"
want "{\"action\":\"unlock\",\"key\":\"$KEY\"}" done
wait_for running 300
grep -q '"image": ".*@sha256:0000' /var/lib/sidecar-addons/state.json && fail "Navidrome wasn't updated"

step "Lock: Navidrome stops and its folder is unreadable"
want '{"action":"lock"}' done
[[ "$(page app/)" == 000 ]] || fail "Navidrome still answers after locking"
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
[[ ! -e /var/lib/sidecar-addons/images/music && ! -e /etc/caddy/addons/music.caddy ]] || fail "parts of Navidrome are left"
want '{"action":"remove","id":"music","delete_data":true}' done
[[ ! -e "$DATA" ]] || fail "the data is still there"
! getent passwd sc-music >/dev/null || fail "Navidrome's account is still there"
[[ "$(state)" == available* ]] || fail "state is $(state)"

# ---- an add-on from a file: whoami, a tiny page that shows the request it got

manifest() { # manifest VERSION DIGEST NETWORK [ID]
  cat <<TOML
id = "${4:-hello}"
name = "Hello"
summary = "Shows what Sidecar's front door sends"
icon = "no-such-icon"
version = "$1"
image = "docker.io/traefik/whoami@sha256:$2"
download_mb = 5
data = "/data"
[page]
port = 8080
[needs]
network = "$3"
memory_mb = 96
[env]
WHOAMI_PORT_NUMBER = "8080"
TOML
}
# file ACTION VERSION DIGEST NETWORK [ID]
file() { python3 -c 'import json,sys; print(json.dumps({"action": sys.argv[1], "file": sys.stdin.read()}))' "$1" < <(manifest "${@:2}"); }
HELLO=200689790a0a0ea48ca45992e0450bc26ccab5307375b41c84dfc4f2475937ab   # v1.11.0
OLDER=1699d99cb4b9acc17f74ca670b3d8d0b7ba27c948b3445f0593b58ebece92f04   # v1.10.4
OTHER=c2c89736959e8830c3db090e2f54500499ceb0460267f91dce494728d7327770   # v1.11.0, only for the other kind of processor
[[ "$(uname -m)" == x86_64 ]] || OTHER=4f90b33ddca9c4d4f06527070d6e503b16d71016edea036842be2a84e60c91cb

step "A file is read before anything happens, and can't pass for Navidrome"
want "$(file review_file 1.0 "$HELLO" none)" '"from_file":true'
[[ "$(state hello)" == gone ]] || fail "reviewing installed it"
want "$(file install_file 1.0 "$HELLO" none music)" "belongs to one of Sidecar's own"
want '{"action":"install_file","file":"id = 1"}' "isn't a valid add-on"

step "Install it"
want "$(file install_file 1.0 "$OLDER" none)" done
wait_for running 300 hello
[[ "$(page "")" == 200 ]] || fail "its page answered $(page "")"
want '{"action":"list"}' '"icon":"blocks"'

step "Updates that can't work leave the version before running"
want "$(file install_file 1.1 "$(printf '0%.0s' {1..64})" none)" done
wait_for running 300 hello
[[ "$(state hello)" == *"1.0 Not updated"* && "$(page "")" == 200 ]] || fail "state is $(state hello)"
want "$(file install_file 1.1 "$OTHER" none)" done
wait_for running 300 hello
[[ "$(state hello)" == *"1.0 Not updated"*"is made for"* ]] || fail "state is $(state hello)"

step "An update replaces the program and what it may reach"
grep -q "default-src 'self'" /etc/caddy/addons/hello.caddy || fail "its page may call out through the browser"
want "$(file install_file 2.0 "$HELLO" internet)" done
wait_for running 300 hello
[[ "$(state hello)" == "running 2.0 " && "$(page "")" == 200 ]] || fail "state is $(state hello)"
grep -q "default-src" /etc/caddy/addons/hello.caddy && fail "its site wasn't rewritten"
nft list chain inet sidecar_addons addon_hello | grep -q 192.168.0.0/16 || fail "its firewall rules weren't rewritten"

if [[ -n "$CADDYFILE" ]]; then
  step "The front door keeps the sign-in cookie and other add-ons' requests away from it"
  # Stands in for Authelia: lets everyone in.
  python3 -c 'import http.server as s
class H(s.BaseHTTPRequestHandler):
    def do_GET(self): self.send_response(200); self.send_header("Remote-User", "tester"); self.end_headers()
    do_POST = do_GET
    def log_message(self, *a): pass
s.HTTPServer(("127.0.0.1", 9091), H).serve_forever()' &
  signin=$!
  sleep 1
  site=hello.apps.10.12.194.1.sslip.io
  door() { curl -sk -m 20 --resolve "$site:443:127.0.0.1" -b "a=1; authelia_session=secret" "$@" "https://$site/"; }
  got=$(door)
  [[ "$got" == *"Remote-User: tester"* && "$got" == *"a=1"* ]] || fail "the page got: $got"
  [[ "$got" != *secret* ]] || fail "the add-on saw the sign-in cookie"
  status() { door -o /dev/null -w '%{http_code}' -X POST "$@"; }
  [[ "$(status -H "Origin: https://$site")" == 200 ]] || fail "its own page can't send anything"
  [[ "$(status -H 'Origin: null' -H 'Sec-Fetch-Site: same-origin')" == 200 ]] || fail "its own forms are refused"
  [[ "$(status -H 'Origin: https://music.apps.10.12.194.1.sslip.io' -H 'Sec-Fetch-Site: same-site')" == 403 ]] || fail "another add-on's page got through"
  kill $signin
fi

step "Remove it, keeping the data: it stays on the list until that's erased"
want '{"action":"remove","id":"hello","delete_data":false}' done
[[ "$(state hello)" == available* ]] || fail "state is $(state hello)"
want "$(file review_file 3.0 "$HELLO" none)" '"has_kept_data":true'
want '{"action":"install","id":"hello"}' done
wait_for running 300 hello
want '{"action":"remove","id":"hello","delete_data":true}' done
[[ "$(state hello)" == gone && ! -e /var/lib/sidecar-addons/data/hello && ! -e /etc/caddy/addons/hello.caddy ]] || fail "parts of it are left"
! getent passwd sc-hello >/dev/null || fail "its account is still there"

# ---- the rest of the catalog, with their own start scripts

step "Kiwix starts without books, and notices one that's added"
want '{"action":"install","id":"kiwix"}' done
wait_for running 600 kiwix
[[ "$(page "")" == 200 ]] || fail "Kiwix's page answered $(page "")"
books="/var/lib/sidecar-addons/data/kiwix/folders/Kiwix books"
entries() { curl -s -m 10 "http://127.0.0.1:$PORT/catalog/v2/entries" | grep -c '<entry>' || true; }
[[ "$(entries)" == 0 ]] || fail "Kiwix has $(entries) books already"
curl -sSfL --retry 3 -o /tmp/book.zim https://raw.githubusercontent.com/kiwix/libkiwix/15.0.0/test/data/zimfile.zim
install -o sidecar -g sidecar -m 0644 /tmp/book.zim "$books/Ray Charles.zim"
for _ in {1..30}; do [[ "$(entries)" == 1 ]] && break; sleep 2; done
[[ "$(entries)" == 1 ]] || fail "Kiwix didn't notice the book"
grep -q "frame-ancestors 'self' https://sidecar" /etc/caddy/addons/kiwix.caddy || fail "Kiwix can't show its books"
want '{"action":"remove","id":"kiwix","delete_data":true}' done

step "FreshRSS sets itself up, as an account of its own inside the container"
want '{"action":"install","id":"freshrss"}' done
wait_for running 600 freshrss
# (No `grep -q` after it: that ends early, which fails curl and with it the pipe.)
reader() { curl -s -m 10 "$@" "http://127.0.0.1:$PORT/i/"; }
reader -H 'Remote-User: tester' | grep logged_in >/dev/null || fail "FreshRSS didn't take Sidecar's sign-in"
! reader | grep logged_in >/dev/null || fail "FreshRSS lets anyone in"
! reader -i -H 'Remote-User: tester' | grep -i "frame-ancestors 'none'" >/dev/null || fail "FreshRSS can't be shown in the dashboard"
pid=$(pgrep -f 'httpd -D FOREGROUND' | tail -1)
first=$(awk -F: '$1 == "sc-freshrss" {print $2}' /etc/subuid)
[[ "$(awk '/^Uid/ {print $2}' "/proc/$pid/status")" == $((first + 99)) ]] || fail "FreshRSS runs as someone else"
[[ "$(awk '/^CapEff/ {print $2}' "/proc/$pid/status")" == 0000000000000000 ]] || fail "FreshRSS has privileges"
[[ "$(stat -c %u /var/lib/sidecar-addons/data/freshrss/app)" == $((first + 99)) ]] || fail "its data belongs to someone else"

step "FreshRSS fetches a feed, and keeps its articles over a lock"
articles() { reader -H 'Remote-User: tester' | grep -c 'FreshRSS/releases/tag' || true; }
for _ in {1..30}; do [[ "$(articles)" != 0 ]] && break; sleep 2; done
[[ "$(articles)" != 0 ]] || fail "no articles: $(tail -n 3 /var/lib/sidecar-addons/data/freshrss/app/users/sidecar/log.txt)"
want '{"action":"lock"}' done
want "{\"action\":\"unlock\",\"key\":\"$KEY\"}" done
wait_for running 300 freshrss
[[ "$(articles)" != 0 ]] || fail "the articles are gone"
want '{"action":"remove","id":"freshrss","delete_data":true}' done
[[ ! -e /var/lib/sidecar-addons/data/freshrss ]] || fail "FreshRSS's data is still there"

step "Vaultwarden runs in the box, knows its address, and can't stay open without the vault"
want '{"action":"install","id":"vaultwarden"}' done
wait_for running 600 vaultwarden
passwords() { curl -s -m 10 "$@"; }
site=vaultwarden.apps.10.12.194.1.sslip.io
passwords "http://127.0.0.1:$PORT/api/config" | grep "\"vault\":\"https://$site\"" >/dev/null || fail "it doesn't know its address"
passwords -i "http://127.0.0.1:$PORT/" | grep -i '^content-security-policy' | grep 'https://sidecar.10.12.194.1.sslip.io' >/dev/null ||
  fail "Vaultwarden can't be shown in the dashboard"
# The one change to its page: no check on the internet when making an account.
main=$(passwords "http://127.0.0.1:$PORT/" | grep -o 'app/main\.[0-9a-f]*\.js' | awk 'NR == 1')
passwords "http://127.0.0.1:$PORT/$main" | grep -c '"checkForBreaches",this[.a-zA-Z]*control(!1)' >/dev/null || fail "making an account would fail offline"
want '{"action":"set_options","id":"vaultwarden","keep_running":true}' "always locks with the vault"
[[ -s /var/lib/sidecar-addons/data/vaultwarden/app/db.sqlite3 ]] || fail "it has no database"
want '{"action":"lock"}' done
[[ "$(page "")" == 000 ]] || fail "Vaultwarden still answers after locking"
[[ ! -e /var/lib/sidecar-addons/data/vaultwarden/app/db.sqlite3 ]] || fail "its files are readable after locking"
if [[ -n "$CADDYFILE" ]]; then
  # With or without the vault, the dashboard can tell whether the browser trusts the address.
  grep -q 'respond /.well-known/sidecar-ping 204' /etc/caddy/addons/vaultwarden.caddy || fail "the dashboard can't check its address"
fi
want "{\"action\":\"unlock\",\"key\":\"$KEY\"}" done
wait_for running 300 vaultwarden
want '{"action":"remove","id":"vaultwarden","delete_data":true}' done
[[ ! -e /var/lib/sidecar-addons/data/vaultwarden ]] || fail "Vaultwarden's data is still there"

echo; echo "All add-on checks passed."
