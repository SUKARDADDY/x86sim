#!/bin/sh
# Retail devices' host programs, from external/idroid (x86sim's fork of iDroid, branch x86sim): ikernel (iDroid's
# stand-in for XNU, which runs Apple's unmodified iPhone firmware; guest arm64 code runs under external/dynarmic) and
# fwprep (prepares the firmware: unpacks the System volume and the OS cryptex, patches the shared cache, writes the
# IOKit registry, makes a Data volume). docs/RETAIL.md.
#   build/retail.sh [dest]   dest default build/retail/target (the checkout's copy; the core finds it there,
#                            core/src/retail/mod.rs `bin`); release AppImages carry both in their bin/
#   RETAIL_BUILD             CMake build dir (default $X86SIM_SCRATCH/retail/build-ikernel)
#   GO                       a Go toolchain at least as new as fwprep's go.mod asks (default: `go` on PATH if new
#                            enough, else Go $GO_VER downloaded once into $X86SIM_SCRATCH/retail/go, sha256 checked)
# Needs cmake, ninja, clang / clang++ (C++20), curl, tar, patch.
set -e
X=$(cd "$(dirname "$0")/.." && pwd)
X86SIM_ROOT=$X; . "$X/cli/lib/config.sh"
DEST=$(mkdir -p "${1:-$X/build/retail/target}" && cd "${1:-$X/build/retail/target}" && pwd)
B=${RETAIL_BUILD:-$X86SIM_SCRATCH/retail/build-ikernel}
SRC=$X/external/idroid
DYN=$X/external/dynarmic
GO_VER=${GO_VER:-1.27.5}
GO_SHA=${GO_SHA:-174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91}
[ -f "$SRC/CMakeLists.txt" ] || { echo "retail: external/idroid is not checked out (make submodules)" >&2; exit 1; }
[ -f "$DYN/CMakeLists.txt" ] || { echo "retail: external/dynarmic is not checked out (make submodules)" >&2; exit 1; }
for t in cmake ninja clang clang++ curl tar patch; do
	command -v "$t" >/dev/null || { echo "retail: $t is needed (see the top of build/retail.sh)" >&2; exit 1; }
done

# ikernel: static, with dynarmic built in (iDroid's CMakeLists.txt: IDROID_DYNARMIC on a non-arm64 host)
CC_LAUNCH=$(command -v ccache || true)
if [ ! -f "$B/build.ninja" ]; then
	mkdir -p "$B"
	cmake -S "$SRC" -B "$B" -G Ninja -DCMAKE_BUILD_TYPE=RelWithDebInfo -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \
		-DIDROID_DYNARMIC="$DYN" ${CC_LAUNCH:+-DCMAKE_C_COMPILER_LAUNCHER=$CC_LAUNCH -DCMAKE_CXX_COMPILER_LAUNCHER=$CC_LAUNCH} \
		> "$B/cmake.log" 2>&1 || { tail -30 "$B/cmake.log"; exit 1; }
fi
nice ninja -C "$B" -j"${JOBS:-$(nproc)}" ikernel
cp "$B/ikernel" "$DEST/.ikernel.new" && mv -f "$DEST/.ikernel.new" "$DEST/ikernel"

# fwprep: Go, with iDroid's patched APFS reader (tools/fwprep/with-apfs.sh); the module versions are pinned in its go.sum
go_ok() {
	v=$("$1" env GOVERSION 2>/dev/null | sed 's/^go//') || return 1
	want=$(sed -n 's/^go //p' "$SRC/tools/fwprep/go.mod")
	[ "$(printf '%s\n%s\n' "$want" "$v" | sort -V | head -1)" = "$want" ]
}
if [ -z "$GO" ]; then
	if command -v go >/dev/null && go_ok go; then
		GO=go
	else
		GD=$X86SIM_SCRATCH/retail/go-$GO_VER
		if [ ! -x "$GD/bin/go" ]; then
			mkdir -p "$X86SIM_SCRATCH/retail"
			T=$X86SIM_SCRATCH/retail/go$GO_VER.tar.gz
			curl -fsSL -o "$T" "https://go.dev/dl/go$GO_VER.linux-amd64.tar.gz"
			echo "$GO_SHA  $T" | sha256sum -c --quiet || { rm -f "$T"; echo "retail: Go download checksum mismatch" >&2; exit 1; }
			rm -rf "$GD.part" && mkdir -p "$GD.part" && tar -xzf "$T" -C "$GD.part" --strip-components=1 && mv "$GD.part" "$GD"
			rm -f "$T"
		fi
		GO=$GD/bin/go
	fi
fi
GODIR=$(cd "$(dirname "$GO")" 2>/dev/null && pwd) || GODIR=
export PATH="${GODIR:+$GODIR:}$PATH" GOTOOLCHAIN=local GOFLAGS=-mod=mod
export GOCACHE=${GOCACHE:-$X86SIM_SCRATCH/retail/gocache} GOPATH=${GOPATH:-$X86SIM_SCRATCH/retail/gopath}
export TMPDIR=${TMPDIR:-$X86SIM_SCRATCH/retail/tmp}
mkdir -p "$TMPDIR"
"$SRC/tools/fwprep/with-apfs.sh" build -trimpath -o "$DEST/.fwprep.new" . && mv -f "$DEST/.fwprep.new" "$DEST/fwprep"
git -C "$SRC" rev-parse HEAD > "$DEST/VERSION" 2>/dev/null || true
echo "retail: $DEST/ikernel $DEST/fwprep"
