#!/usr/bin/env bash
# End-to-end test of sync (docs/sync.md) with the real engine: turning it on, an SSH server, a
# Windows share and S3 storage, conflicts, deletions, encryption, locking. The servers run in a
# network namespace, so they are "another computer". Needs root on a throwaway machine with
# systemd, ext4, nftables, sshd, samba and syncthing (CI): it creates accounts and changes /etc.
#
#   sudo ADDONS_TEST=throwaway-machine deploy/addons/test-sync.sh path/to/sidecar-addons
set -euo pipefail
[[ "${ADDONS_TEST:-}" == throwaway-machine ]] || { echo "Only for throwaway machines; see the top of this file." >&2; exit 2; }
BIN="${1:?path to the sidecar-addons program}"
HERE="$(cd "$(dirname "$0")" && pwd)"
trap 'echo "stopped at line $LINENO: $BASH_COMMAND" >&2' ERR
SOCK=/run/sidecar-addons/addons.sock
SYNC=/var/lib/sidecar-addons/data/sync
KEY=$(printf '0a%.0s' {1..32})
IP=10.77.0.2
W=/srv/sync-test   # the other computer's files
T=/tmp/sync-test   # its servers' settings
[[ ! -e /srv/sync-test && ! -e /tmp/sync-test ]] || { echo "/srv/sync-test or /tmp/sync-test is left from an earlier run; remove them first." >&2; exit 2; }

step() { echo; echo "== $* ($(date +%T))"; }
fail() { echo "FAIL: $*" >&2; journalctl --no-pager -n 12 -u sidecar-addons 2>/dev/null || true; tail -n 12 $T/sshd.log 2>/dev/null || true; exit 1; }
ask() {
  python3 - "$SOCK" "$1" <<'PY'
import socket, sys
s = socket.socket(socket.AF_UNIX); s.settimeout(150); s.connect(sys.argv[1])
s.sendall(sys.argv[2].encode() + b"\n")
print(s.makefile().readline().strip())
PY
}
sync() { ask "{\"action\":\"sync\",\"sync\":$1}"; }
want() { local got; got=$(sync "$1"); [[ "$got" == *"$2"* ]] || fail "asked $1, got $got"; }
look() { # look PYTHON: an expression over s (the status) and c (connections by name)
  sync '{"do":"status"}' | python3 -c 'import json,sys
s = json.load(sys.stdin)["sync"]; c = {x["name"]: x for x in s["connections"]}
print(eval(sys.argv[1]))' "$1"
}
wait_for() { # wait_for SECONDS PYTHON
  local i
  for ((i = 0; i < $1 * 2; i++)); do
    [[ "$(look "$2")" == True ]] && return
    sleep 0.5
  done
  fail "never came true: $2; status: $(sync '{"do":"status"}')"
}
first() { # first NAME: waits for the first sync
  wait_for 60 "c['$1']['last_ok'] is not None or c['$1']['state'] in ('failed', 'offline', 'held', 'unsure')"
  [[ "$(look "c['$1']['state']")" == idle ]] || fail "$1 is $(look "c['$1']")"
}
now() { # now NAME [STATE]: syncs and waits for the outcome
  local id; id=$(look "c['$1']['id']")
  want "{\"do\":\"sync_now\",\"id\":\"$id\"}" done
  wait_for 60 "c['$1']['state'] != 'syncing'"
  [[ "$(look "c['$1']['state']")" == "${2:-idle}" ]] || fail "$1 is $(look "c['$1']")"
}
fingerprint() {
  local got; got=$(sync "{\"do\":\"check_server\",\"host\":\"$IP\"}")
  grep -o 'SHA256:[^"]*' <<<"$got" || fail "no fingerprint: $got"
}
as_web() { setpriv --reuid=sidecar --regid=sidecar --groups="$(getent group sidecar-sync | cut -d: -f3)" sh -c "umask 077; $1"; }
others() { ip netns exec home "$@"; }

step "Another computer with an SSH server, a Windows share and S3 storage"
for u in sidecar sidecar-sync; do
  id $u >/dev/null 2>&1 || useradd --system --user-group --home-dir /nonexistent --shell /usr/sbin/nologin $u
done
id homeuser >/dev/null 2>&1 || useradd --create-home --shell /bin/sh homeuser
echo 'homeuser:correct horse' | chpasswd
mkdir -p $T/smb; chmod 755 $T
install -d -o homeuser $W $W/share $W/s3 $W/s3/bucket
ip netns add home
ip link add sc-test type veth peer name eth0 netns home
ip addr add 10.77.0.1/24 dev sc-test; ip link set sc-test up
ip -n home addr add $IP/24 dev eth0; ip -n home link set eth0 up; ip -n home link set lo up
mkdir -p /run/sshd
ssh_up() { # ssh_up KEY-FILE
  others /usr/sbin/sshd -E $T/sshd.log -o LogLevel=VERBOSE -f /dev/null -h "$1" -o PidFile=$T/sshd.pid -o PasswordAuthentication=yes \
    -o UsePAM=no -o "Subsystem=sftp internal-sftp"
  sleep 0.5
}
ssh-keygen -q -t ed25519 -N '' -f $T/hostkey1
ssh-keygen -q -t ed25519 -N '' -f $T/hostkey2
ssh_up $T/hostkey1
cat > $T/smb.conf <<CONF
[global]
  server role = standalone server
  private dir = $T/smb
  lock directory = $T/smb
  state directory = $T/smb
  cache directory = $T/smb
  pid directory = $T/smb
  ncalrpc dir = $T/smb/rpc
  disable netbios = yes
  load printers = no
[Shared]
  path = $W/share
  read only = no
CONF
printf 'smbpass\nsmbpass\n' | smbpasswd -c $T/smb.conf -s -a homeuser >/dev/null
others smbd -s $T/smb.conf -D --debuglevel=0

step "Start the manager"
install -m 0755 "$BIN" /usr/local/bin/sidecar-addons
mkdir -p /etc/sidecar; echo "SIDECAR_DOMAIN=10.12.194.1.sslip.io" > /etc/sidecar/host.env
install -d -m 0755 /etc/caddy/addons /var/lib/sidecar-addons/data
install -m 0644 "$HERE/../systemd/sidecar-addons.service" /etc/systemd/system/
systemctl daemon-reload
systemctl restart sidecar-addons
finish() {
  systemctl stop sidecar-addons || true
  # shellcheck disable=SC2046
  kill $(jobs -p) $(ip netns pids home) 2>/dev/null || true
  ip netns del home || true
}
trap finish EXIT
for _ in {1..50}; do [[ -S "$SOCK" ]] && break; sleep 0.2; done
want '{"do":"status"}' '"open":false'
want '{"do":"turn_on"}' "nlock"

step "Turn sync on: downloads the engine and makes an encrypted folder"
[[ "$(ask "{\"action\":\"unlock\",\"key\":\"$KEY\"}")" == *done* ]] || fail "unlock"
want '{"do":"turn_on"}' done
wait_for 300 "s['engine']['state'] in ('ready', 'failed')"
[[ "$(look "s['engine']['state'], s['open']")" == "('ready', True)" ]] || fail "$(look s)"
[[ "$(look "s['public_key'].startswith('ssh-ed25519 ')")" == True ]] || fail "no key"
ENGINE=$(echo /var/lib/sidecar-addons/sync-engine/*/rclone)

step "SSH: who the server is has to be confirmed, and the password has to be right"
ssh_form() { echo "{\"name\":\"$1\",\"kind\":\"ssh\",\"folder\":\"$2\",\"host\":\"$IP\",\"user\":\"homeuser\",$3}"; }
form=$(ssh_form Home $W/home '"password":"correct horse"')
want "{\"do\":\"connect\",\"connection\":$form}" "fingerprint"
print=$(fingerprint)
[[ "$print" == "$(ssh-keygen -lf $T/hostkey1.pub | cut -d' ' -f2)" ]] || fail "wrong fingerprint $print"
bad=$(ssh_form Home $W/home "\"password\":\"wrong\",\"fingerprint\":\"$print\"")
want "{\"do\":\"connect\",\"connection\":$bad}" "refused the sign-in"
install -d -o homeuser $W/home $W/home/Trip
echo "from home" > $W/home/Trip/plan.txt; chown homeuser $W/home/Trip/plan.txt
form=$(ssh_form Home $W/home "\"password\":\"correct horse\",\"fingerprint\":\"$print\"")
want "{\"do\":\"connect\",\"connection\":$form}" done
first Home
HOME_DIR=$SYNC/folders/Home
[[ "$(cat $HOME_DIR/Trip/plan.txt)" == "from home" ]] || fail "the file didn't arrive"
! grep -rqs "correct horse" $SYNC || fail "the password is stored as it is"

step "The web app and the engine can both change files; nobody else can read them"
as_web "cd $HOME_DIR; echo 'from sidecar' > new.txt; chmod 660 new.txt; mkdir Trip/photos hollow; chmod 2770 Trip/photos hollow; echo p > Trip/photos/1.jpg; chmod 660 Trip/photos/1.jpg"
now Home
[[ "$(cat $W/home/new.txt)" == "from sidecar" && -f $W/home/Trip/photos/1.jpg && -d $W/home/hollow ]] || fail "not at the other end"
echo changed-at-home > $W/home/Trip/photos/1.jpg
now Home
grep -q changed-at-home $HOME_DIR/Trip/photos/1.jpg || fail "a change to a file the web app saved didn't arrive"
as_web "rm -r /var/lib/sidecar-addons/data/sync/folders/Home/Trip/photos" || fail "the web app can't delete what the engine saved"
now Home
[[ ! -e $W/home/Trip/photos ]] || fail "the deletion didn't reach the other end"
! setpriv --reuid=homeuser --regid=homeuser --clear-groups ls $SYNC 2>/dev/null || fail "others can look in"

step "Changed on both sides: both versions stay, and the page hears about it"
echo mine > $HOME_DIR/new.txt; sleep 1.5; echo "theirs, later" > $W/home/new.txt
now Home
[[ "$(cat $HOME_DIR/new.txt)" == "theirs, later" && "$(cat $HOME_DIR/new.conflict1.txt)" == mine ]] || fail "$(ls $HOME_DIR)"
[[ "$(look "c['Home']['conflicts']")" == "['new.conflict1.txt']" ]] || fail "conflict not reported: $(look "c['Home']")"

step "Many deletions wait for the owner; so does a folder that went missing"
for i in {1..40}; do echo "$i" > $W/home/n"$i".txt; done
now Home
rm /srv/sync-test/home/n*.txt
now Home held
[[ -f $HOME_DIR/n40.txt ]] || fail "deleted without asking"
id=$(look "c['Home']['id']")
want "{\"do\":\"sync_now\",\"id\":\"$id\",\"allow_deletions\":true}" done
wait_for 60 "c['Home']['state'] == 'idle'"
[[ ! -e $HOME_DIR/n40.txt ]] || fail "still there after saying yes"
mv /srv/sync-test/home /srv/sync-test/gone; install -d -o homeuser $W/home
now Home failed
[[ -f $HOME_DIR/Trip/plan.txt ]] || fail "an empty folder at the other end emptied Synced"
rmdir /srv/sync-test/home; mv /srv/sync-test/gone /srv/sync-test/home
now Home

step "The server is off, then another one answers in its place"
kill "$(cat $T/sshd.pid)"; sleep 0.5
now Home offline
ssh_up $T/hostkey2
now Home failed
echo "  $(look "c['Home']['message']")"
[[ "$(look "'identity changed' in c['Home']['message']")" == True ]] || fail "$(look "c['Home']")"

step "SSH with the Sidecar's own key, and an encrypted folder"
print=$(fingerprint)
# sshd ignores the key when others can write to the home folder, as on some CI machines.
echo "  home folder: $(stat -c '%A %U' /home/homeuser)"
chmod 750 /home/homeuser
install -d -o homeuser -m 700 /home/homeuser/.ssh
look "s['public_key']" > /home/homeuser/.ssh/authorized_keys; chown homeuser /home/homeuser/.ssh/authorized_keys
chmod 600 /home/homeuser/.ssh/authorized_keys
form=$(ssh_form "Sealed box" sealed "\"use_key\":true,\"encrypt\":true,\"fingerprint\":\"$print\"")
want "{\"do\":\"connect\",\"connection\":$form}" done
first "Sealed box"
as_web "cd '$SYNC/folders/Sealed box'; echo 'very secret' > diary.txt; chmod 660 diary.txt"
now "Sealed box"
[[ "$(find /home/homeuser/sealed -type f | wc -l)" == 2 ]] || fail "not there: $(find /home/homeuser/sealed)"
! grep -rq "very secret" /home/homeuser/sealed || fail "readable at the other end"
! find /home/homeuser/sealed | grep -q diary || fail "its name is readable at the other end"
id=$(look "c['Sealed box']['id']")
seal=$(sync "{\"do\":\"show_key\",\"id\":\"$id\"}" | python3 -c 'import json,sys; print(json.load(sys.stdin)["sync"]["key"])')
printf '[x]\ntype = crypt\nremote = /home/homeuser/sealed\npassword = %s\n' "$("$ENGINE" obscure "$seal")" > $T/x.conf
[[ "$("$ENGINE" --config $T/x.conf cat x:diary.txt)" == "very secret" ]] || fail "the key doesn't open it elsewhere"

step "Windows share and S3 storage"
smb='{"name":"NAS","kind":"smb","folder":"Shared\\Docs","host":"'$IP'","user":"homeuser","password":"smbpass"}'
want "{\"do\":\"connect\",\"connection\":$smb}" done
first NAS
others "$ENGINE" serve s3 $W/s3 --addr $IP:9000 --auth-key AKEY,s3cret/+x --vfs-cache-mode writes --cache-dir $T/s3 >$T/s3.log 2>&1 &
sleep 1
s3='{"name":"Bucket","kind":"s3","folder":"bucket/docs","host":"http://'$IP':9000","user":"AKEY","password":"s3cret/+x"}'
want "{\"do\":\"connect\",\"connection\":$s3}" done
first Bucket
for at in NAS Bucket; do
  as_web "cd $SYNC/folders/$at; mkdir dir void; chmod 2770 dir void; echo hello > 'dir/a b.txt'; chmod 660 'dir/a b.txt'"
  now $at
  now $at
  [[ -d $SYNC/folders/$at/void ]] || fail "$at lost an empty folder"
done
[[ -f "$W/share/Docs/dir/a b.txt" ]] || fail "not there: $(find $W/share)"
s3_now=":s3,provider=Rclone,endpoint='http://$IP:9000',access_key_id=AKEY,secret_access_key='s3cret/+x':bucket/docs/dir/a b.txt"
[[ "$("$ENGINE" --config /dev/null cat "$s3_now")" == hello ]] || fail "not in the S3 storage"
rm "/srv/sync-test/share/Docs/dir/a b.txt"
now NAS
[[ ! -e "$SYNC/folders/NAS/dir/a b.txt" ]] || fail "a deletion on the share didn't arrive"

step "The engine reaches other computers, not the Sidecar's own services"
python3 -m http.server 8099 --bind 10.77.0.1 >/dev/null 2>&1 &
sleep 1
curl -s -m 5 -o /dev/null http://10.77.0.1:8099/ || fail "the test server isn't up"
! setpriv --reuid=sidecar-sync --regid=sidecar-sync --clear-groups curl -s -m 5 -o /dev/null http://10.77.0.1:8099/ || fail "it reached the Sidecar"

step "A folder that Syncthing on the server shares with another device"
st() { setpriv --reuid=homeuser --regid=homeuser --clear-groups env HOME=$T/st "$@"; }
install -d -o homeuser $T/st $W/st1 $W/st2
for n in 1 2; do st syncthing generate --home=$T/st/$n --no-default-folder >/dev/null 2>&1; done
id1=$(st syncthing --home=$T/st/1 --device-id); id2=$(st syncthing --home=$T/st/2 --device-id)
for n in 1 2; do
  python3 - $T/st/$n/config.xml $n "$id1" "$id2" $W/st$n <<'PY'
import copy, sys, xml.etree.ElementTree as E
path, n, id1, id2, folder = sys.argv[1:]
t = E.parse(path); r = t.getroot()
for d in r.findall("device"): r.remove(d)
for i, d in enumerate((id1, id2), 1):
    e = E.SubElement(r, "device", id=d, name=f"d{i}")
    E.SubElement(e, "address").text = f"tcp://127.0.0.1:2200{i}"
# Like a folder made in Syncthing's own page: its defaults, conflict copies included.
f = copy.deepcopy(r.find("defaults/folder"))
for d in f.findall("device"): f.remove(d)
for k, v in dict(id="shared", label="shared", path=folder, rescanIntervalS="2", fsWatcherDelayS="1").items(): f.set(k, v)
r.append(f)
for d in (id1, id2): E.SubElement(f, "device", id=d)
o = r.find("options")
off = dict(globalAnnounceEnabled="false", localAnnounceEnabled="false", relaysEnabled="false",
           natEnabled="false", crashReportingEnabled="false", urAccepted="-1", autoUpgradeIntervalH="0",
           listenAddress=f"tcp://127.0.0.1:2200{n}")
for k, v in off.items():
    for x in o.findall(k): o.remove(x)
    E.SubElement(o, k).text = v
r.find("gui/address").text = f"127.0.0.1:838{n}"
t.write(path)
PY
  others setpriv --reuid=homeuser --regid=homeuser --clear-groups env HOME=$T/st \
    syncthing serve --home=$T/st/$n --no-browser --no-restart >$T/st$n.log 2>&1 &
done
until_true() { local i; for i in {1..60}; do eval "$1" && return; sleep 0.5; done; fail "never came true: $1; $(tail -3 $T/st1.log)"; }
until_true "[[ -e $W/st1/.stfolder ]]"
form=$(ssh_form Shared $W/st1 "\"password\":\"correct horse\",\"fingerprint\":\"$print\"")
want "{\"do\":\"connect\",\"connection\":$form}" done
first Shared
D=$SYNC/folders/Shared
as_web "cd $D; echo 'to the laptop' > note.txt; head -c 20000000 /dev/urandom > big.bin; chmod 660 note.txt big.bin"
now Shared
until_true "cmp -s $D/big.bin $W/st2/big.bin"
until_true "[[ -e $W/st2/note.txt ]]"
echo "from the laptop" | st tee $W/st2/laptop.txt >/dev/null
until_true "[[ -e $W/st1/laptop.txt ]]"
both() { # both TEXT TEXT: each is in some file, here and on the laptop
  local t d
  for d in $D $W/st2; do for t in "$@"; do grep -rqsF "$t" "$d" || return 1; done; done
}
# The same file changed here and on the laptop, before either heard of the other.
echo "edited on sidecar" > $D/note.txt; sleep 1.5
echo "edited on the laptop, later" | st tee $W/st2/note.txt >/dev/null
until_true "grep -q later $W/st1/note.txt"
now Shared
[[ -f $D/laptop.txt ]] || fail "the laptop's file didn't arrive"
grep -q later $D/note.txt || fail "the laptop's version is gone: $(ls $D)"
grep -q sidecar $D/note.conflict1.txt || fail "the Sidecar's version is gone: $(ls $D)"
until_true "[[ -e $W/st2/note.conflict1.txt ]]"
# The same, while Syncthing is still passing on the laptop's version.
for i in {1..6}; do
  echo "race $i, sidecar" > $D/race$i.txt
  now Shared
  until_true "[[ -e $W/st2/race$i.txt ]]"
  echo "race $i, sidecar again" > $D/race$i.txt
  sleep "0.$((i * 3 % 10))"
  echo "race $i, laptop again, longer" | st tee $W/st2/race$i.txt >/dev/null
  sleep "0.$((i * 7 % 10))"
  now Shared
done
sleep 5
now Shared
sleep 3
for i in {1..6}; do both "race $i, sidecar again" "race $i, laptop again" || fail "race $i lost a version: $(grep -rs "race $i," $D $W/st1 $W/st2)"; done
echo "  $(find $D -name '*conflict*' -printf '%f ')"
[[ "$(look "c['Shared']['conflict_count'] >= 7")" == True ]] || fail "not all conflicts are reported: $(look "c['Shared']")"
[[ ! -e $D/.stfolder ]] || fail "Syncthing's own marker was copied"
sleep 3
now Shared
! find $W/st1 $W/st2 $D -name '*.partial' | grep . || fail "sync left unfinished files behind"
# (Syncthing may still have one of its own on the laptop, and clears it up itself.)
! find $D -name '.syncthing.*' | grep . || fail "Syncthing's unfinished files were copied"

step "Lock: the folder closes, and opens again with the vault"
[[ "$(ask '{"action":"lock"}')" == *done* ]] || fail "lock"
[[ ! -e $SYNC/folders ]] || fail "names are readable after locking"
[[ "$(look "s['open'], s['connections']")" == "(False, [])" ]] || fail "$(look s)"
ask "{\"action\":\"unlock\",\"key\":\"$KEY\"}" >/dev/null
wait_for 60 "s['open'] and c['NAS']['state'] == 'idle'"
[[ "$(cat $HOME_DIR/Trip/plan.txt)" == "from home" ]] || fail "the files are gone"
want '{"do":"set_options","keep_running":true,"every_minutes":5}' done
ask '{"action":"lock"}' >/dev/null
[[ "$(look "s['open'], s['every_minutes']")" == "(True, 5)" ]] || fail "it closed although it should stay open"

step "Disconnect: the other end is never touched"
id=$(look "c['Home']['id']")
want "{\"do\":\"disconnect\",\"id\":\"$id\",\"delete_files\":true}" done
[[ ! -e $HOME_DIR && -f $W/home/Trip/plan.txt ]] || fail "wrong files deleted"
id=$(look "c['Sealed box']['id']")
want "{\"do\":\"disconnect\",\"id\":\"$id\",\"delete_files\":false}" done
[[ "$(look "s['leftovers']")" == "['Sealed box']" ]] || fail "$(look s)"
want '{"do":"delete_leftover","name":"Sealed box"}' done
[[ "$(look "s['leftovers']")" == "[]" ]] || fail "$(look s)"

echo; echo "All sync checks passed."
