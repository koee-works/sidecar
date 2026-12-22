#!/bin/bash
# Runs after sidecar-firstboot.service (ExecStopPost). Sidecar has no screen and no login, and
# its logs are lost at power-off, so if first boot failed this blinks the green LED fast and
# leaves the log on the card's boot partition, which any computer can open. After a first boot
# that worked, it removes an old report.
set -uo pipefail

BOOT=""
for d in /boot/firmware /boot; do
  if [[ -f "$d/config.txt" ]]; then BOOT="$d"; break; fi
done
REPORT="${BOOT:+$BOOT/sidecar-problem.txt}"

if [[ "${SERVICE_RESULT:-success}" == success ]]; then
  [[ -n "$REPORT" ]] && rm -f "$REPORT"
  exit 0
fi

/usr/local/lib/sidecar/sidecar-led problem
[[ -n "$REPORT" ]] || exit 0
{
  echo "Sidecar couldn't finish its first start ($SERVICE_RESULT)."
  echo "Please report it, with this file: https://github.com/koee-works/sidecar/issues"
  echo
  echo "Version: $(cat /usr/local/share/sidecar/VERSION 2>/dev/null || echo unknown)"
  echo "Board:   $(tr -d '\0' 2>/dev/null < /proc/device-tree/model || echo unknown)"
  echo
  journalctl -b --no-pager -o short-monotonic \
    -u sidecar-boot -u sidecar-gadget -u sidecar-firstboot | tail -n 200
} | sed 's/$/\r/' > "$REPORT"
sync
