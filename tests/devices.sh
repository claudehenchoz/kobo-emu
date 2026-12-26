#!/bin/bash
# Set up, boot, tap and put to sleep each model (default: all), four at a time.
# Screenshots end up in build/test. The devices are separate from the usual ones,
# in build/devices-test, and deleted when they pass.
cd "$(dirname "$0")/.." || exit 1
emu=host/target/debug/kobo-emu
export KOBO_EMU_SET=test emu out=build/test
mkdir -p $out

check() {
    d=$1; k="timeout 300 $emu -d $d"; log=$out/$d.log; t=$SECONDS; profile=devices/${d%-6}.toml
    fail() { echo "FAIL $d: $1 ($log)"; [ -n "$pid" ] && kill "$pid"; exit 1; }
    # Saves a screenshot that differs from an earlier one, or gives up.
    changed() {
        for _ in $(seq 20); do
            sleep 1; $k screenshot "$2"; cmp -s "$1" "$2" || return 0
        done
        return 1
    }
    timeout 400 $emu setup --force "$d" > "$log" 2>&1 || fail "setup"
    $emu run --headless --trace "$d" >> "$log" 2>&1 &
    pid=$!
    $k wait >> "$log" 2>&1 || fail "no home screen"
    $k screenshot $out/$d-home.png >> "$log" 2>&1 || fail "screenshot"
    w=$(awk "/^width/{print \$3}" $profile); h=$(awk "/^height/{print \$3}" $profile)
    python3 tests/upright.py $out/$d-home.png || fail "screen is not upright"
    dpi=$(awk '/^dpi/{print $3}' $profile)
    # "My Books" in the bar at the bottom
    $k tap $((w * 37 / 100)) $((h - 70 * dpi / 300)) || fail "tap"
    changed $out/$d-home.png $out/$d-books.png || fail "tap did nothing"
    $k wait --still --limit 60 >> "$log" 2>&1 || fail "screen does not rest"
    $k key power && $k wait --asleep --limit 90 >> "$log" 2>&1 || fail "no sleep"
    $k screenshot $out/$d-sleep.png
    $k key power
    changed $out/$d-sleep.png $out/$d-woken.png || fail "did not wake up"
    id=$($k exec 'kobo_config.sh 2>/dev/null; at="-s -p /dev/mmcblk0"; [ -e /dev/mmcblk0p6 ] && at="-S 1 -p /dev/mmcblk0p6"; for f in PCB CPU DisplayResolution Wifi; do ntx_hwconfig $at $f; done' 2>/dev/null | tr '\n' ' ')
    $k poweroff >> "$log" 2>&1 || fail "power off"
    wait "$pid" || fail "emulator exit status $?"
    rm -r "build/devices-test/${d:?}"
    echo "ok   $d: $id($((SECONDS - t)) s)"
}
export -f check
[ $# -gt 0 ] || set -- $($emu devices | awk '{print $1}')
printf '%s\n' "$@" | xargs -P 4 -I{} bash -c 'check {}'
