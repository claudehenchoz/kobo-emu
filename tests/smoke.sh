#!/bin/bash
# Try a build of kobo-emu the way an app developer would use it.
# Usage: tests/smoke.sh [KOBO_EMU [MODEL]]. Needs the internet and takes about
# 3 minutes. Its device is in a temporary folder, or in KOBO_EMU_HOME.
set -eu
emu=$(realpath "${1:-host/target/debug/kobo-emu}")
export KOBO_EMU_HOME=${KOBO_EMU_HOME:-$(mktemp -d)}
model=${2:-libra-h2o}
out=$KOBO_EMU_HOME/smoke
mkdir -p "$out"
k() { "$emu" -d "$model" "$@"; }
step() { echo "[$SECONDS s] $*"; }
trap 'r=$?; [ $r = 0 ] || { echo "FAILED in: $BASH_COMMAND"; tail -n 30 "$KOBO_EMU_HOME"/devices/$model/*.log; }; k poweroff --force 2> /dev/null || true; exit $r' EXIT

step "$($emu --version), requirements"; k doctor
step "download, setup and start"; k start
k status
k screenshot "$out/home.png"
python3 "$(dirname "$0")/upright.py" "$out/home.png"
step "tap"; k measure --json tap 470 1610 | tee "$out/tap.json"
grep -q '"first_update_ms": [0-9]' "$out/tap.json"
step "copy files"; head -c 3000000 /dev/urandom > "$out/sent"
k push "$out/sent" /mnt/onboard/data; k pull /mnt/onboard/data "$out/back"; cmp "$out/sent" "$out/back"
step "snapshot"; k snapshot save clean; k exec rm /mnt/onboard/data; k snapshot load clean
k exec test -e /mnt/onboard/data
step "install a mod"; k install nickelmenu; k exec test -d /mnt/onboard/.adds/nm
step "Wi-Fi"; k wifi on; k exec 'wget -q -O - http://example.com' | grep -qi html
k snapshot load clean; k wait --still
step "sleep"; k key power; k wait --asleep --limit 90; k key power; k wait --still
step "shut down"; k poweroff
step "start from a snapshot"; k start --snapshot clean; k exec test -e /mnt/onboard/data; k poweroff
step "all good"
