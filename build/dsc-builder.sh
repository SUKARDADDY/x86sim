#!/bin/sh
# x86sim-dsc-builder: builds an iOS simulator dyld shared cache (dyld_sim_shared_cache_arm64) on Linux from a
# RuntimeRoot's on-disk dylibs (iOS 26.x runtimes ship without a prebuilt shared cache; issue #363).
# Port of Apple's open-source dyld (dyld-1378, APSL-2.0) update_dyld_sim_shared_cache + mrm_shared_cache_builder,
# using the POSIX compatibility shims and patches in linux/dsc-builder/. A second builder, x86sim-dsc-builder-1323, is
# the same port of dyld-1323.3 (dyld-linux.patch + dyld-1323-linux.patch): iOS 26.0-26.3's dyld_sim (dyld-1323) cannot use a dyld-1378
# cache, and has no support for caches whose dylibs are removed from disk (runtimefetch.rs picks the builder).
#
#   build/dsc-builder.sh [dest]   dest default linux/dsc-builder/target (release AppImages copy x86sim-dsc-builder
#                                 into bin/ beside ipsw, 7zz and rcodesign)
#   DSCBUILDER_DL                 download and build dir (default: dest's parent/dscbuilder-build)
#   CC / CXX                      C / C++ compiler with -fblocks support (default: clang / clang++)
#   JOBS                          parallel compile jobs (default: nproc)
#
# Needs curl, tar, patch, and clang / clang++ (C++20 + -fblocks); no external crypto or SQLite libraries.
# The result: dest/x86sim-dsc-builder, dest/x86sim-dsc-builder-1323, dest/LICENSE, dest/VERSION.
set -e
X=$(cd "$(dirname "$0")/.." && pwd)
DEST=${1:-$X/linux/dsc-builder/target}
DL=${DSCBUILDER_DL:-$(dirname "$DEST")/dscbuilder-build}
CC=${CC:-clang}
CXX=${CXX:-clang++}
JOBS=${JOBS:-$(nproc)}

DYLD_TAG=dyld-1378
DYLD_SHA=509c8b081153a7b9ff08d6ddf0a681c0ab5190e1e336ef2e9748b801bdb9c59e
DYLD1323_TAG=dyld-1323.3
DYLD1323_SHA=9696c72b4800da6941adc51f26cc40629ccb9f965e78c1324bebaf219c43be75
XNU_TAG=xnu-12377.121.6
CCTOOLS_TAG=cctools-1035.1.102
LLVM_TAG=llvmorg-20.1.0
DISPATCH_TAG=swift-6.1-RELEASE

for t in curl tar patch "$CC" "$CXX" strip; do
	command -v "$t" >/dev/null || { echo "dsc-builder: $t is needed (see the top of build/dsc-builder.sh)" >&2; exit 1; }
done

PATCH_SHA=$(find "$X/linux/dsc-builder" -type f ! -path '*/target/*' ! -path '*/dscbuilder-build/*' | LC_ALL=C sort | xargs sha256sum | sha256sum | cut -c1-16)
WANT="dyld $DYLD_TAG + $DYLD1323_TAG, patch $PATCH_SHA"
if [ -f "$DEST/VERSION" ] && [ "$(cat "$DEST/VERSION")" = "$WANT" ] && [ -x "$DEST/x86sim-dsc-builder" ] && [ -x "$DEST/x86sim-dsc-builder-1323" ]; then
	echo "  dsc-builder $WANT (already there: $DEST)"
	exit 0
fi

DLD=$DL/downloads
mkdir -p "$DLD"

fetch() {  # <url> <file> <sha256>
	if [ ! -s "$DLD/$2" ]; then
		curl -fsSL --retry 3 --retry-all-errors -o "$DLD/$2.part" "$1" && mv "$DLD/$2.part" "$DLD/$2"
	fi
	h=$(sha256sum "$DLD/$2" | cut -d' ' -f1)
	[ "$h" = "$3" ] || { echo "dsc-builder: $2: sha256 $h, expected $3" >&2; exit 1; }
}

XNU="https://raw.githubusercontent.com/apple-oss-distributions/xnu/$XNU_TAG"
CCT="https://raw.githubusercontent.com/apple-oss-distributions/cctools/$CCTOOLS_TAG"
BLK="https://raw.githubusercontent.com/swiftlang/swift-corelibs-libdispatch/$DISPATCH_TAG"

fetch "https://github.com/apple-oss-distributions/dyld/archive/refs/tags/$DYLD_TAG.tar.gz" "$DYLD_TAG.tar.gz" "$DYLD_SHA"
fetch "https://github.com/apple-oss-distributions/dyld/archive/refs/tags/$DYLD1323_TAG.tar.gz" "$DYLD1323_TAG.tar.gz" "$DYLD1323_SHA"
fetch "$XNU/osfmk/mach/kern_return.h"            kern_return.h     2d4b89f7cf91cf7bffafe457cdba8884c3f2e5596a9ef7d5e4a9ea4b239558d8
fetch "$XNU/osfmk/mach/machine.h"                machine.h         75117a186aa6a2683690b487c1ce19b52b3151340dd5301877d46bbe832a11c5
fetch "$XNU/osfmk/mach/vm_prot.h"                vm_prot.h         9bd46e36981064d2bf7230d455284e5ffc0d810c3d5fa4b9a99dafe238cb13ef
fetch "$XNU/osfmk/mach/shared_region.h"          shared_region.h   386b5a7d1c11f2b3a8a2cbb28b4ee5b2265e73d1be7bd3e6eb608007852d4d1f
fetch "$XNU/EXTERNAL_HEADERS/mach-o/loader.h"    loader.h          f99be61ea63eb480f9ee6daba7c04af377be4932c62e04ef044895f2e556bbd3
fetch "$CCT/include/mach-o/nlist.h"              nlist.h           7614a0c4f918b19b5a95cdf6202140b668c9a34e0ebaa9583645614061990d25
fetch "$CCT/include/mach-o/reloc.h"              reloc.h           2c011c2a5266c4f3966a3eed80fb3348e0c0dc3a545bff36319a8b46d984f327
fetch "$CCT/include/mach-o/fat.h"                fat.h             19925cdb5fed9b5b7981b05420856f65b99abb54bca34ea95e0e581da8cc580f
fetch "$CCT/include/mach-o/arm64/reloc.h"        arm64_reloc.h     76d1ba5e3cde0526e2dfb38a5458db3f0405319ed5b65c8bc470d021e6467a6e
fetch "$CCT/include/mach-o/x86_64/reloc.h"       x86_64_reloc.h    36b36fcf4e3ad747d890ac93b4b6518c711f02b604143a67520842b99f448ba1
fetch "$CCT/include/mach-o/ranlib.h"             ranlib.h          6ea4f0a7721a1a68819a2ddd725d215131d4c7e37d3ce4857673da3cbf73fdb6
fetch "$CCT/include/mach-o/stab.h"               stab.h            1f4b7f644eee647c5a18189df5637db448e56eb29f6eb908d5d7ec23c2861870
fetch "https://raw.githubusercontent.com/llvm/llvm-project/$LLVM_TAG/libunwind/include/mach-o/compact_unwind_encoding.h" \
                                                 compact_unwind_encoding.h 06f58e9d0058583b6da91ca2328fa663f80d089496a4979754ee7608fe9bd877
fetch "$BLK/src/BlocksRuntime/Block.h"           Block.h           bb5b39ec8934dd016346507204b435592deac561380e4b39cfd891c6b14d385f
fetch "$BLK/src/BlocksRuntime/Block_private.h"   Block_private.h   c0aa9d9ef457141787430a408ec1e6c67ff08168e09c7d5f9c9ffef7030cb837
fetch "$BLK/src/BlocksRuntime/runtime.c"         runtime.c         b64e619d365d09a444a275a2dec0e8d2129ed811b74231ec6a230a2ac363f3cc
fetch "$BLK/src/BlocksRuntime/data.c"            data.c            f332e0e05c179dadd982344352c2ab7bb80e142ba31d24f9f8b7cdd488a07f69
fetch "$BLK/LICENSE"                             dispatch-LICENSE  0ca84095d1de77cad1a866ebbad28f8db98a0826c6055d92b0608c5baa1643e2

WORK=$DL/work
SRC=$WORK/dyld-$DYLD_TAG
INC=$WORK/inc
BLKDIR=$WORK/BlocksRuntime
OBJ=$WORK/obj
rm -rf "$WORK"
mkdir -p "$WORK" "$INC/mach" "$INC/mach-o/arm64" "$INC/mach-o/x86_64" "$BLKDIR" "$OBJ"

SRC1323=$WORK/dyld-$DYLD1323_TAG
tar -xzf "$DLD/$DYLD_TAG.tar.gz" -C "$WORK"
tar -xzf "$DLD/$DYLD1323_TAG.tar.gz" -C "$WORK"
# The Linux port: dyld-linux.patch for both versions (its hunks land at other lines in dyld-1323, never elsewhere: no
# fuzz), then each version's own part; the runtime walk and the executable-file check are the same in both. A hunk
# whose context doesn't match exactly fails the build instead of applying with fuzz.
for s in "$SRC:1378" "$SRC1323:1323"; do
	for p in dyld-linux dyld-${s##*:}-linux dyld-executable dyld-symlinks; do
		patch -d "${s%:*}" -p1 -s --fuzz=0 --no-backup-if-mismatch < "$X/linux/dsc-builder/$p.patch"
	done
done

cp -a "$X/linux/dsc-builder/shim-inc/." "$INC/"
cp "$DLD/kern_return.h" "$DLD/machine.h" "$DLD/vm_prot.h" "$DLD/shared_region.h" "$INC/mach/"
cp "$DLD/loader.h" "$DLD/nlist.h" "$DLD/reloc.h" "$DLD/fat.h" "$DLD/ranlib.h" "$DLD/stab.h" "$DLD/compact_unwind_encoding.h" "$INC/mach-o/"
cp "$DLD/arm64_reloc.h"  "$INC/mach-o/arm64/reloc.h"
cp "$DLD/x86_64_reloc.h" "$INC/mach-o/x86_64/reloc.h"
cp "$DLD/Block.h" "$DLD/Block_private.h" "$DLD/runtime.c" "$DLD/data.c" "$BLKDIR/"

# Compile BlocksRuntime (2 tiny C files from swift-corelibs-libdispatch) and RFC 6234's SHA / HMAC reference code (under
# the CommonCrypto / corecrypto shims), and check the shims against known answers before anything is built with them
"$CC" -O2 -ffunction-sections -fdata-sections -w -I"$BLKDIR" -c "$BLKDIR/runtime.c" -o "$OBJ/blocks_runtime.o"
"$CC" -O2 -ffunction-sections -fdata-sections -w -I"$BLKDIR" -c "$BLKDIR/data.c"    -o "$OBJ/blocks_data.o"
RFC=$X/linux/dsc-builder/third_party/rfc6234
for f in sha1 sha224-256 sha384-512 usha hmac; do
	"$CC" -O2 -ffunction-sections -fdata-sections -w -c "$RFC/$f.c" -o "$OBJ/rfc6234_$f.o"
done
"$CC" -O2 -Wall -Wextra -I"$INC" -I"$RFC" -o "$WORK/sha_test" "$X/linux/dsc-builder/sha_test.c" "$OBJ"/rfc6234_*.o
"$WORK/sha_test"

# Exact list of dyld-1378 translation units needed for update_dyld_sim_shared_cache + mrm_shared_cache_builder
SRCS="
cache_builder/ASLRTracker.cpp
cache_builder/BuilderConfig.cpp
cache_builder/BuilderFileSystem.cpp
cache_builder/BuilderOptions.cpp
cache_builder/CacheDylib.cpp
cache_builder/Chunk.cpp
cache_builder/Error.cpp
cache_builder/IMPCaches.cpp
cache_builder/NewAdjustDylibSegments.cpp
cache_builder/NewSharedCacheBuilder.cpp
cache_builder/Optimizers.cpp
cache_builder/PerfectHashWriter.cpp
cache_builder/SectionCoalescer.cpp
cache_builder/SubCache.cpp
cache_builder/Timer.cpp
cache_builder/mrm_shared_cache_builder.cpp
cache_builder/update_dyld_sim_shared_cache.cpp
common/AAREncoder.cpp
common/Algorithm.cpp
common/CRC32c.cpp
common/CachePatching.cpp
common/Diagnostics.cpp
common/DyldSharedCache.cpp
common/FileManager.cpp
common/MachOFile.cpp
common/MachOLayout.cpp
common/MachOLoaded.cpp
common/MetadataVisitor.cpp
common/MurmurHash.cpp
common/ObjCVisitor.cpp
common/OptimizerSwift.cpp
common/PerfectHash.cpp
common/PropertyList.cpp
common/SwiftVisitor.cpp
common/TargetPolicy.cpp
common/Utilities.cpp
dyld/DyldDelegates.cpp
dyld/DyldProcessConfig.cpp
dyld/DyldRuntimeState.cpp
dyld/JustInTimeLoader.cpp
dyld/Loader.cpp
dyld/PrebuiltLoader.cpp
dyld/PrebuiltObjC.cpp
dyld/PrebuiltSwift.cpp
lsl/Allocator.cpp
mach_o/Architecture.cpp
mach_o/Archive.cpp
mach_o/BindOpcodes.cpp
mach_o/ChainedFixups.cpp
mach_o/CompactUnwind.cpp
mach_o/DataInCode.cpp
mach_o/DwarfDebug.cpp
mach_o/Error.cpp
mach_o/ExportsTrie.cpp
mach_o/Fixups.cpp
mach_o/FunctionStarts.cpp
mach_o/FunctionVariants.cpp
mach_o/GradedArchitectures.cpp
mach_o/Image.cpp
mach_o/Instructions.cpp
mach_o/LazyLoadDylib.cpp
mach_o/LinkerOptimizationHints.cpp
mach_o/LoggingStub.cpp
mach_o/Misc.cpp
mach_o/NListSymbolTable.cpp
mach_o/ObjC.cpp
mach_o/Platform.cpp
mach_o/Policy.cpp
mach_o/RebaseOpcodes.cpp
mach_o/SplitSeg.cpp
mach_o/Symbol.cpp
mach_o/Universal.cpp
mach_o/UnsafeHeader.cpp
mach_o/Version32.cpp
mach_o/Version64.cpp
mach_o_writer/ArchiveWriter.cpp
mach_o_writer/BindOpcodesWriter.cpp
mach_o_writer/ChainedFixupsWriter.cpp
mach_o_writer/ChunkBumpAllocator.cpp
mach_o_writer/CompactUnwindWriter.cpp
mach_o_writer/DataInCodeWriter.cpp
mach_o_writer/ExportsTrieWriter.cpp
mach_o_writer/FunctionStartsWriter.cpp
mach_o_writer/FunctionVariantsWriter.cpp
mach_o_writer/LazyLoadDylibWriter.cpp
mach_o_writer/LinkerOptimizationHintsWriter.cpp
mach_o_writer/NListSymbolTableWriter.cpp
mach_o_writer/RebaseOpcodesWriter.cpp
mach_o_writer/SplitSegWriter.cpp
mach_o_writer/UniversalWriter.cpp
mach_o_writer/UnsafeHeaderWriter.cpp
other-tools/FileUtils.cpp
other-tools/MiscFileUtils.cpp
"

# build_dyld <dyld source dir> <output binary> [extra translation units]: SRCS that exist in that dyld (dyld-1323 has
# no PerfectHashWriter, CRC32c, LazyLoadDylib(Writer) or UnsafeHeader(Writer); its Header / HeaderWriter / Cksum)
build_dyld() {
	S=$1; OUT=$2; shift 2
	O=$OBJ/$(basename "$S")
	mkdir -p "$O"
	CXXFLAGS="-std=c++20 -O2 -fblocks -ffunction-sections -fdata-sections -w \
	-DBUILDING_CACHE_BUILDER=1 -DBUILDING_SIM_CACHE_BUILDER=1 -DBUILDING_MACHO_WRITER=1 \
	-DTARGET_OS_MAC=1 -DTARGET_OS_OSX=1 \
	-include $INC/linux_compat.h \
	-I$INC -I$BLKDIR -I$RFC \
	-I$S/include -I$S/include/mach-o \
	-I$S/common -I$S/dyld -I$S/lsl \
	-I$S/mach_o -I$S/mach_o_writer -I$S/other-tools \
	-I$S/libdyld -I$S/framework -I$S/cache_builder"
	UNITS=$(for s in $SRCS "$@"; do [ -f "$S/$s" ] && echo "$s"; done)

	# Compile in parallel
	for f in linux_support hostdylib; do "$CXX" $CXXFLAGS -c "$X/linux/dsc-builder/$f.cpp" -o "$O/$f.o"; done
	printf '%s\n' $UNITS | xargs -P "$JOBS" -I {} sh -c '
		s="$1"; o="$2/$(printf "%s" "$s" | tr "/" "_").o"
		exec "$3" $4 -c "$5/$s" -o "$o"
	' _ {} "$O" "$CXX" "$CXXFLAGS" "$S"

	"$CXX" -Wl,--gc-sections -static-libstdc++ -static-libgcc \
		-o "$WORK/$OUT" "$OBJ"/*.o "$O"/*.o -lpthread -ldl -lm
}
build_dyld "$SRC" x86sim-dsc-builder
build_dyld "$SRC1323" x86sim-dsc-builder-1323 \
	mach_o/Header.cpp mach_o_writer/HeaderWriter.cpp common/Cksum.cpp

T=$DEST.tmp$$
rm -rf "$T"
mkdir -p "$T"
strip --strip-unneeded -o "$T/x86sim-dsc-builder" "$WORK/x86sim-dsc-builder"
strip --strip-unneeded -o "$T/x86sim-dsc-builder-1323" "$WORK/x86sim-dsc-builder-1323"

{
	echo "x86sim-dsc-builder: built by build/dsc-builder.sh from:"
	echo "  - Apple dyld ($DYLD_TAG and $DYLD1323_TAG), Apple XNU ($XNU_TAG) and cctools ($CCTOOLS_TAG) headers: APSL-2.0"
	echo "  - LLVM libunwind compact_unwind_encoding.h ($LLVM_TAG): Apache-2.0 WITH LLVM-exception"
	echo "  - swift-corelibs-libdispatch BlocksRuntime ($DISPATCH_TAG): Apache-2.0"
	echo "  - RFC 6234's SHA and HMAC reference code (linux/dsc-builder/third_party/rfc6234): BSD-3-Clause (IETF Trust)"
	echo "  - Linux compatibility shims and host-dylib placeholders (linux/dsc-builder/): GPL-3.0-or-later,"
	echo "    except hostdylib.cpp's export lists, from Apple's dyld-1378: APSL-2.0"
	echo
	echo "==== dyld ($DYLD_TAG): APPLE_LICENSE"
	cat "$SRC/APPLE_LICENSE"
	echo
	echo "==== swift-corelibs-libdispatch ($DISPATCH_TAG): LICENSE"
	cat "$DLD/dispatch-LICENSE"
	echo
	echo "==== RFC 6234 reference code: LICENSE"
	cat "$RFC/LICENSE"
} > "$T/LICENSE"

echo "$WANT" > "$T/VERSION"
rm -rf "$DEST"
mv "$T" "$DEST"
echo "  dsc-builder $WANT: $(du -h "$DEST/x86sim-dsc-builder" | cut -f1) in $DEST"
