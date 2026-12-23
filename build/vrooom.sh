#!/bin/sh
# vrooom, a second CPU Vulkan driver beside lavapipe (build/lavapipe.sh): a device renders on it only when its GPU
# setting names it (`x86sim gpu set vrooom`; linux/mtlvk/src/gpus.rs finds it at <mtlvk's dir>/../vrooom). Built from a
# pinned commit of our fork (github.com/x86sim/vrooom, branch x86sim: Google's vrooom and what iOS needs to draw fast),
# without its window systems: one library that needs libc, libm and libgcc_s.
#   build/vrooom.sh [dest]     dest default linux/mtlvk/target/vrooom (the checkout's copy; release AppImages carry it
#                              at the same path in their payload)
#   VROOOM_DL                  source and build dir (default: dest's parent/vrooom-build)
#   VROOOM_REPO, VROOOM_COMMIT another source
# Needs git, cargo, clang and ar.
# The result: dest/libvulkan_vrooom.so, dest/vrooom_icd.json, dest/LICENSE, dest/VERSION.
set -e
X=$(cd "$(dirname "$0")/.." && pwd)
VROOOM_REPO=${VROOOM_REPO:-https://github.com/x86sim/vrooom.git}
VROOOM_COMMIT=${VROOOM_COMMIT:-3727b1f7d8a4bfa2a061890d02fc23d72c87b823}
DEST=${1:-$X/linux/mtlvk/target/vrooom}
DL=${VROOOM_DL:-$(dirname "$DEST")/vrooom-build}
for t in git cargo clang ar strip; do
	command -v "$t" >/dev/null || { echo "vrooom: $t is needed (see the top of build/vrooom.sh)" >&2; exit 1; }
done
WANT="vrooom $VROOOM_COMMIT"
if [ -f "$DEST/VERSION" ] && [ "$(cat "$DEST/VERSION")" = "$WANT" ] && [ -f "$DEST/libvulkan_vrooom.so" ]; then
	echo "  $WANT (already there: $DEST)"
	exit 0
fi
S=$DL/src
[ -d "$S/.git" ] || git init -q "$S"
git -C "$S" cat-file -e "$VROOOM_COMMIT^{commit}" 2>/dev/null || git -C "$S" fetch -q --depth 1 "$VROOOM_REPO" "$VROOOM_COMMIT"
git -C "$S" checkout -q -f "$VROOOM_COMMIT"
(cd "$S" && VROOOM_WSI=none CARGO_TARGET_DIR=$DL/target cargo build --release --locked -q -p vrooom-icd)
T=$DEST.tmp$$
rm -rf "$T"
mkdir -p "$T"
strip --strip-unneeded -o "$T/libvulkan_vrooom.so" "$DL/target/release/libvulkan_vrooom.so"
sed -e 's|@LIBRARY_PATH@|./libvulkan_vrooom.so|' -e 's|@API_VERSION@|1.4.369|' "$S/vrooom_icd.json.in" > "$T/vrooom_icd.json"
{
	echo "vrooom (libvulkan_vrooom.so): https://github.com/google/vrooom with x86Sim's changes, commit $VROOOM_COMMIT of"
	echo "$VROOOM_REPO, built by build/vrooom.sh. Under the license below. The Rust crates linked in:"
	echo
	(cd "$S" && cargo tree --locked -q -p vrooom-icd -e normal --prefix none -f '{p}: {l}') | grep -v "^vrooom-" | sed 's/ (\*)$//' | LC_ALL=C sort -u
	echo
	cat "$S/LICENSE"
} > "$T/LICENSE"
echo "$WANT" > "$T/VERSION"
rm -rf "$DEST"
mv "$T" "$DEST"
echo "  $WANT: $(du -sh "$DEST" | cut -f1) in $DEST"
