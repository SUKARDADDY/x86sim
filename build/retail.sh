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
# Needs cmake, ninja, clang / clang++ (C++20), lld and llvm-objcopy (the guest's video decoders, arm64), curl, tar, patch; for the GPU part also cargo (rustup), unzip and
# X11's development headers (build/release/deps-ubuntu.sh). RETAIL_GPU=0 builds without the GPU part.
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
for t in cmake ninja clang clang++ ld.lld llvm-objcopy curl tar patch; do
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
# iDroid's release APK, pinned by its sha256: the guest's parts x86Sim does not build yet (they are iOS Mach-Os built
# with Xcode: docs/WORKAROUNDS.md), taken from its assets
APK_VER=${RETAIL_BUNDLE_VER:-v0.12.0}
APK_SHA=${RETAIL_BUNDLE_SHA:-3990d036f47aebf5391faa9812a79b5ca5a536f70c7f93c8b4c9f528ff3fada8}
APK=$X86SIM_SCRATCH/retail/iDroid-$APK_VER.apk
apk() {
	if ! echo "$APK_SHA  $APK" | sha256sum -c --quiet 2>/dev/null; then
		mkdir -p "$X86SIM_SCRATCH/retail"
		curl -fsSL -o "$APK.part" "https://github.com/tiann/iDroid/releases/download/$APK_VER/iDroid-$APK_VER.apk"
		echo "$APK_SHA  $APK.part" | sha256sum -c --quiet || { rm -f "$APK.part"; echo "retail: iDroid $APK_VER checksum mismatch" >&2; exit 1; }
		mv "$APK.part" "$APK"
	fi
}

# The GPU (RETAIL_GPU=0: none; docs/RETAIL.md "GPU"): Metal in the guest drawn by the host's GPU through iDroid's path,
# reims-vgpu's paravirtual Metal device on metal2vulkan:
# - reims-vgpu's host library, headless (the frames come back over ikernel's panel link, not in a window of its own),
#   from the sources and patches iDroid pins (scripts/gpu-sources.sh; Rust, its rust-toolchain.toml's nightly), on
#   x86Sim's own metal2vulkan (external/metal2vulkan, the commit this tree pins), which the simulator runs on too: it
#   carries iDroid's whole metal2vulkan series, merged, and its floor takes a Vulkan 1.2 device such as Dozen;
# - gpu-host (iDroid's gpu/host), built for Linux with gpu/host/linux's stand-ins for Android's window API;
# - the guest's Metal driver, reims-graphics.bundle (an arm64e iOS Mach-O): taken from iDroid's release, pinned by its
#   sha256, until x86Sim builds it on Linux with its own iPhoneOS SDK (docs/WORKAROUNDS.md): the iPhone's and iPad's,
#   the watch's (watch/) and the Mac's (mac/); the Apple TV's and HomeView's (tv/) and the Vision Pro's (vision/) are
#   the watch's, made theirs by fwprep. Their wire version must be the library's.
# SDL3 (the library's window crate links it) needs X11's development headers, XScrnSaver's and XTest's among them
# (build/release/deps-ubuntu.sh).
if [ "${RETAIL_GPU:-1}" != 0 ]; then
	command -v cargo >/dev/null && command -v unzip >/dev/null || { echo "retail: the GPU part needs cargo (rustup) and unzip (RETAIL_GPU=0 skips it)" >&2; exit 1; }
	GS=${RETAIL_GPU_SRC:-$X86SIM_SCRATCH/retail/gpu-src}
	mkdir -p "$GS"
	IDROID_GPU_SRC=$GS "$SRC/scripts/gpu-sources.sh" reims-vgpu
	# x86Sim's own patches to reims-vgpu, on iDroid's series for this build alone (build/retail-patches/reims-vgpu/,
	# in name order): iDroid's series is written against iDroid's metal2vulkan, ours is newer, and iDroid's own CI checks
	# each of its patches against its own. Each patch says until when it is needed (its Upstream-Status). They go on
	# the working copy before the build and come off after it, so that gpu-sources.sh finds it as it left it.
	RP=$X/build/retail-patches/reims-vgpu
	# reims-vgpu's Cargo.toml takes metal2vulkan from ../metal2vulkan: x86Sim's, at the commit this tree pins, made anew
	# when that changes (iDroid's own copy, an earlier build's, goes too: it has no stamp)
	M2V=$GS/metal2vulkan
	# (CI checks it out only where it builds mtlvk too)
	[ -e "$X/external/metal2vulkan/Cargo.toml" ] || git -C "$X" submodule update --init --depth 1 external/metal2vulkan
	m2v_rev=$(git -C "$X" rev-parse HEAD:external/metal2vulkan)
	if [ "$(cat "$M2V/.x86sim-stamp" 2>/dev/null)" != "$m2v_rev" ]; then
		rm -rf "$M2V.new"
		git clone -q --no-checkout "$X/external/metal2vulkan" "$M2V.new"
		git -C "$M2V.new" -c advice.detachedHead=false checkout -q "$m2v_rev"
		echo "$m2v_rev" > "$M2V.new/.x86sim-stamp"
		rm -rf "$M2V" && mv "$M2V.new" "$M2V"
	fi
	GT=$X86SIM_SCRATCH/retail/gpu-target
	rc=0
	(cd "$GS/reims-vgpu" && for p in "$RP"/*.patch; do [ ! -e "$p" ] || git apply "$p" || exit 1; done &&
		export REIMS_VGPU_HEADLESS=1 CARGO_TARGET_DIR=$GT &&
		nice cargo rustc --release -p reims-vgpu-c --lib --crate-type cdylib --no-default-features \
			-- -C link-arg=-Wl,-soname,libreims_vgpu.so &&
		nice cargo build --release -p reims-vgpu-c -p reims-vgpu-vulkan --no-default-features \
			--bin reims-vgpu-compile) || rc=$?
	git -C "$GS/reims-vgpu" checkout -q -- .
	[ "$rc" = 0 ] || exit "$rc"
	G=$DEST/gpu
	mkdir -p "$G/bin" "$G/lib" "$X86SIM_SCRATCH/retail/gpu-inc/android" "$X86SIM_SCRATCH/retail/gpu-inc/media"
	cp "$GT/release/libreims_vgpu_c.so" "$G/lib/.libreims_vgpu.so.new" && mv -f "$G/lib/.libreims_vgpu.so.new" "$G/lib/libreims_vgpu.so"
	cp "$GT/release/reims-vgpu-compile" "$G/bin/.reims-vgpu-compile.new" && mv -f "$G/bin/.reims-vgpu-compile.new" "$G/bin/reims-vgpu-compile"
	for h in android/data_space.h android/hardware_buffer.h android/native_window.h media/NdkImageReader.h; do
		printf '#pragma once\n#include "%s"\n' "$SRC/gpu/host/linux/android_stubs.h" > "$X86SIM_SCRATCH/retail/gpu-inc/$h"
	done
	RVG=$GS/reims-vgpu
	clang++ -std=c++17 -O2 -g -Wall -Wextra -Wno-unused-parameter -Wno-unused-function -Wno-missing-field-initializers \
		-I "$X86SIM_SCRATCH/retail/gpu-inc" -I "$RVG/crates/reims-vgpu-graphics/include" -I "$RVG/crates/reims-vgpu-c/include" \
		-I "$RVG/guest/kext/src" -I "$SRC/kernel" "$SRC/gpu/host/gpu-host.cpp" "$SRC/gpu/host/linux/android_stubs.cpp" "$SRC/gpu/host/linux/keepalive.cpp" \
		-o "$G/bin/.gpu-host.new" -L "$G/lib" -lreims_vgpu -lpthread -ldl -Wl,-rpath,'$ORIGIN/../lib'
	mv -f "$G/bin/.gpu-host.new" "$G/bin/gpu-host"
	# the guest's Metal drivers, from iDroid's release (gpu_dir's folders: core/src/retail/mod.rs `Driver`)
	apk
	B=$X86SIM_SCRATCH/retail/bundle-$APK_VER
	rm -rf "$B" && mkdir -p "$B" && unzip -q "$APK" 'assets/gpu*/reims-graphics.bundle/*' -d "$B"
	WIRE=$(sed -n 's/^#define RGFX_VERSION \([0-9][0-9]*\)$/\1/p' "$RVG/crates/reims-vgpu-graphics/include/reims_graphics_wire.h")
	for d in gpu gpu-watch gpu-mac; do
		[ -n "$(find "$B/assets/$d/reims-graphics.bundle" -name "wire-version-$WIRE")" ] || { echo "retail: iDroid $APK_VER's $d bundle is not wire $WIRE" >&2; exit 1; }
	done
	rm -rf "$G/reims-graphics.bundle" "$G/watch" "$G/mac" "$G/tv" "$G/vision"
	mkdir -p "$G/watch" "$G/mac" "$G/tv" "$G/vision"
	cp -a "$B/assets/gpu/reims-graphics.bundle" "$G/"
	cp -a "$B/assets/gpu-watch/reims-graphics.bundle" "$G/watch/"
	cp -a "$B/assets/gpu-mac/reims-graphics.bundle" "$G/mac/"
	for d in tv vision; do
		"$DEST/fwprep" $d-graphics "$G/watch/reims-graphics.bundle" "$G/$d/reims-graphics.bundle"
	done
	echo "retail: $G (gpu-host, libreims_vgpu.so, reims-graphics.bundle wire $WIRE for every platform)"
fi
# The guest's daemons and drivers (docs/RETAIL.md): idroid-dns (name lookups and en0's service for configd: the
# network), idroid-installd (app installs), idroid-location (the boot's location fix to locationd, and Location Services
# on), the Mac's idroid-mac-input, the speaker's HAL driver (iDroidAudio.driver), in guest/ for iPhone and iPad and
# guest-mac/ for the Mac. The boot puts them in the device's root and registers the daemons with launchd (fwprep job).
apk
GD=$X86SIM_SCRATCH/retail/guest-$APK_VER
rm -rf "$GD" && mkdir -p "$GD" && unzip -q "$APK" 'assets/daemons*/*' 'assets/audio*/iDroidAudio.driver/*' -d "$GD"
for g in guest guest-mac; do
	rm -rf "$DEST/$g" && mkdir -p "$DEST/$g/usr/libexec" "$DEST/$g/Library/Audio/Plug-Ins/HAL"
	cp -a "$GD/assets/audio${g#guest}/iDroidAudio.driver" "$DEST/$g/Library/Audio/Plug-Ins/HAL/"
done
for d in dns location; do cp "$GD/assets/daemons/idroid-$d" "$DEST/guest/usr/libexec/"; done
# the installer, built by x86Sim from its fork (build/mac-build-arm64-shims.sh idroid-installd: it registers an app alone)
cp "$X/host/idroid/arm64-iphoneos/idroid-installd" "$DEST/guest/usr/libexec/"
cp "$GD/assets/daemons-mac/idroid-dns" "$GD/assets/daemons-mac/idroid-mac-input" "$DEST/guest-mac/usr/libexec/"
chmod 755 "$DEST/guest/usr/libexec/"* "$DEST/guest-mac/usr/libexec/"*
echo "retail: $DEST/guest (idroid-dns, idroid-location, iDroidAudio.driver from iDroid $APK_VER; idroid-installd from host/idroid) and guest-mac (idroid-dns, idroid-mac-input, iDroidAudio.driver from iDroid $APK_VER)"
# licenses/, which the AppImage packs: reims-vgpu's (libreims_vgpu.so, reims-vgpu-compile, the Metal drivers) and where
# the source of what is taken from iDroid's APK is (iDroid's own LICENSE appimage.sh takes from external/idroid)
LD=$DEST/licenses
rm -rf "$LD" && mkdir -p "$LD"
if [ "${RETAIL_GPU:-1}" != 0 ]; then
	cp "$RVG/LICENSE" "$LD/reims-vgpu-LICENSE"
	for f in "$RVG"/LICENSES/*; do cp "$f" "$LD/reims-vgpu-$(basename "$f")"; done
fi
cat > "$LD/idroid-guest-SOURCE" <<EOF
The retail devices' guest programs are iOS and macOS Mach-Os. All but the installer (below) are iDroid's release
$APK_VER, taken unchanged from its APK:
  https://github.com/tiann/iDroid/releases/download/$APK_VER/iDroid-$APK_VER.apk (sha256 $APK_SHA)
except bin/gpu/tv/ and bin/gpu/vision/, which fwprep makes from bin/gpu/watch/ (their platform rewritten). iDroid's CI
built them from the tag $APK_VER of https://github.com/tiann/iDroid (.github/workflows/apk.yml, scripts/build-apk.sh),
whose commit is also in x86Sim's fork, https://github.com/x86sim/iDroid (branch x86sim):

  bin/guest/usr/libexec/idroid-dns, bin/guest-mac/usr/libexec/idroid-dns   guest/dns
  bin/guest/usr/libexec/idroid-location                                     guest/location
  bin/guest-mac/usr/libexec/idroid-mac-input                                guest/panel/mac-input.c
  bin/guest*/Library/Audio/Plug-Ins/HAL/iDroidAudio.driver                  guest/audio
  bin/gpu/**/reims-graphics.bundle      reims-vgpu (https://github.com/steelbrain/reims-vgpu) at the commit of the
                                        tag's gpu/sources.lock, with the tag's gpu/patches/reims-vgpu (scripts/build-gpu.sh);
                                        that commit is also the tag idroid-$APK_VER of x86Sim's copy,
                                        https://github.com/x86sim/reims-vgpu

bin/guest/usr/libexec/idroid-installd is built by x86Sim (build/mac-build-arm64-shims.sh idroid-installd) from
guest/installer of x86Sim's fork at the commit external/idroid pins, https://github.com/x86sim/iDroid (branch x86sim).

iDroid's are GPL-3.0-or-later (idroid-LICENSE), reims-vgpu's GPL-2.0-or-later OR LGPL-3.0-or-later (reims-vgpu-LICENSE).
They link Apple's system libraries of the device's own firmware at run time and contain none of them.
EOF
git -C "$SRC" rev-parse HEAD > "$DEST/VERSION" 2>/dev/null || true
echo "retail: $DEST/ikernel $DEST/fwprep"
