#!/bin/bash
# x86Sim: Darling's non-root mode (no user or PID namespaces, X86SIM_DARLING_MODE=nonroot) of a finished AppImage:
# `darling shell echo` prints and returns, and nothing reaches processes outside the container: a bystander process of
# the same user survives a guest's `kill -9 -1` and `darling shutdown`. Both broke in the upstream sync of 2026-12-25:
# the shell never returned and the shutdown sent SIGTERM to every process of the user.
#
#   tests/cli/nonroot-shell.sh APPIMAGE
#
# Without a PID namespace a regression here ends the whole session of the user who runs it, so this refuses to run
# outside one. CI: sudo unshare --pid --fork --kill-child --mount-proc setpriv --reuid=$(id -u) --regid=$(id -g) --init-groups
# --reset-env ... (.github/workflows/build.yml). By hand: unshare --user --map-current-user --pid --fork --kill-child --mount-proc.
set -u
AI=$(readlink -f "${1:?usage: $0 APPIMAGE}")
# (in a PID namespace of its own, process 1 is the command unshare started, not the host's init)
case "$(cat /proc/1/comm)" in systemd|init) echo "refusing to run outside a PID namespace of its own (see the header)"; exit 2;; esac
[ "$(id -u)" != 0 ] || { echo "run as a user: non-root mode refuses root"; exit 2; }
W=$(mktemp -d "${TMPDIR:-/tmp}/nonroot-shell.XXXXXX")
export X86SIM_DATA=$W/data X86SIM_CACHE=$W/cache X86SIM_SCRATCH=$W/scratch X86SIM_DARLING_MODE=nonroot DPREFIX=$W/prefix
# the AppImage unpacks itself under $W (no FUSE needed), which goes with the rest
export APPIMAGE_EXTRACT_AND_RUN=1 SHELL=/bin/bash TMPDIR=$W
mkdir -p "$X86SIM_DATA" "$X86SIM_CACHE" "$X86SIM_SCRATCH"
D=$X86SIM_DATA/darling-prefix/bin/darling
sleep 1000 & bystander=$!
finish() { timeout 30 "$D" shutdown > /dev/null 2>&1; kill "$bystander" 2>/dev/null; chmod -R u+w "$W" 2>/dev/null; rm -rf "$W"; }
trap finish EXIT
fail=0
check() { if eval "$2"; then echo "ok   $1"; else echo "FAIL $1"; fail=1; fi; }

timeout 300 "$AI" shell -c true > "$W/setup.log" 2>&1
check "the AppImage sets up non-root mode" '[ -x "$D" ] || { tail -20 "$W/setup.log"; false; }'
s=$SECONDS
# into files, not $(...): a container that hangs keeps the pipe open, and the test would wait for it
timeout -k 5 180 "$D" shell echo HELLO-FROM-DARLING > "$W/shell1.log" 2>&1; rc=$?
check "darling shell echo prints and returns ($((SECONDS - s)) s, the first one makes the prefix)" '[ $rc = 0 ] && grep -q HELLO-FROM-DARLING "$W/shell1.log" || { echo "exit $rc:"; tail -5 "$W/shell1.log"; false; }'
s=$SECONDS
timeout -k 5 60 "$D" shell echo AGAIN > "$W/shell2.log" 2>&1; rc=$?
check "a second darling shell returns ($((SECONDS - s)) s)" '[ $rc = 0 ] && grep -q AGAIN "$W/shell2.log"'
timeout -k 5 60 "$D" shell sh -c 'kill -9 -1' > /dev/null 2>&1
check "a bystander survives the guest's kill -9 -1" 'kill -0 $bystander 2>/dev/null'
timeout -k 5 60 "$D" shell echo AFTER > "$W/shell3.log" 2>&1
timeout 30 "$D" shutdown > "$W/shutdown.log" 2>&1; rc=$?
check "darling shutdown ($rc)" '[ $rc = 0 ] || { cat "$W/shutdown.log"; false; }'
check "a bystander survives darling shutdown" 'kill -0 $bystander 2>/dev/null'
[ $fail = 0 ] && echo "all ok" || echo "FAILED"
exit $fail
