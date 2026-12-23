#!/bin/bash
# Retail devices' lifecycle without a boot (docs/RETAIL.md): in a private root (X86SIM_ROOT) with a stand-in prepared
# firmware (runtimes/retail/<id>/.ready and root/.system-volume, a sparse disk image), `x86sim device create --retail`
# makes a device whose folder, sim.env and retail.json are right; `device list --json` shows it as kind "retail", off,
# with the firmware's OS; `firmware list --json` names it as the firmware's device and refuses `firmware delete`
# while it exists; `device delete` removes it and counts its sparse disk by what it takes. Needs tools/launcher built.
set -u
X=$(cd "$(dirname "$0")/../.." && pwd)
A=$X/tools/launcher/target/release/x86sim
[ -x "$A" ] || { echo "SKIP: $A not built"; exit 0; }
W=$(mktemp -d "${XDG_CACHE_HOME:-$HOME/.cache}/x86sim-test.XXXXXX"); trap 'rm -rf "$W"' EXIT
mkdir -p "$W/cli/lib" "$W/var"
cp "$X/cli/lib/config.sh" "$W/cli/lib/"
cp "$X"/cli/lib/devicetype*.json "$W/cli/lib/" 2>/dev/null
F=$W/runtimes/retail/iPhone14-7_27.2.1_24B156
mkdir -p "$F/root" "$F/disks"
touch "$F/root/.system-volume" && echo ok > "$F/.ready"
truncate -s 1G "$F/disks/disk0s1"
x() { X86SIM_ROOT=$W X86SIM_SCRATCH=$W/scratch XDG_RUNTIME_DIR=$W/run timeout 30 "$A" "$@"; }
mkdir -p "$W/run" && chmod 700 "$W/run"
fail=0
check() { if eval "$2"; then echo "ok: $1"; else echo "FAIL: $1"; fail=1; fi; }

dev=$(x device create --retail "QA Retail" 2>&1)
check "create prints the folder" '[ "$dev" = "$W/var/device-a64-qa-retail" ]'
check "retail.json names the firmware" 'grep -q "\"firmware\": \"iPhone14-7_27.2.1_24B156\"" "$dev/retail.json"'
check "sim.env has the screen and ring" 'grep -q "^SIMULATOR_MAINSCREEN_WIDTH=1170$" "$dev/sim.env" && grep -q "^SIMFB_RING=/Volumes/SystemRoot.*x86sim-a64-qa-retail-simfb.ring$" "$dev/sim.env"'
check "its own sparse disk image" '[ "$(stat -c %s "$dev/disks/disk0s1")" = 1073741824 ]'
check "a second one by the same name is refused" '! x device create --retail "QA Retail" >/dev/null 2>&1'
check "the model name device models lists works too" 'x device create --model "iPhone 14 (retail)" qa2 >/dev/null 2>&1 && [ -f "$W/var/device-a64-qa2/retail.json" ]'
j=$(x device list --json 2>/dev/null)
check "device list --json: kind retail, off, iOS 27.2.1" 'python3 -c "import json,sys; p=[p for p in json.loads(sys.argv[1])[\"phones\"] if p[\"id\"]==\"device-a64-qa-retail\"][0]; assert p[\"kind\"]==\"retail\" and p[\"state\"]==\"off\" and p[\"os\"]==\"iOS 27.2.1\" and p[\"model\"]==\"iPhone 14 (retail)\" and p[\"installed\"], p" "$j"'
f=$(x firmware list --json 2>/dev/null)
check "firmware list --json: installed, with its devices" 'python3 -c "import json,sys; f=json.loads(sys.argv[1])[\"firmwares\"][0]; assert f[\"installed\"] and sorted(f[\"devices\"])==[\"QA Retail\",\"qa2\"], f" "$f"'
check "firmware delete is refused while devices use it" '! x firmware delete iPhone14,7 >/dev/null 2>&1 && [ -d "$F/root" ]'
check "stop of a retail device that is off" 'x stop "QA Retail" >/dev/null 2>&1'
chmod 000 "$dev/volume/work"   # as overlayfs leaves its work folder
d=$(x device delete "QA Retail" --json 2>/dev/null)
check "device delete removes it, its sparse disk counted by its blocks" 'python3 -c "import json,sys; d=json.loads(sys.argv[1]); assert d[\"freed_bytes\"] < 100<<20, d" "$d" && [ ! -e "$dev" ]'
x device delete qa2 >/dev/null 2>&1
check "firmware delete once no device uses it" 'x firmware delete iPhone14,7 >/dev/null 2>&1 && [ ! -e "$F" ]'
exit $fail
