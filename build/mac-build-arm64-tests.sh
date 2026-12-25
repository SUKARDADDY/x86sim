#!/bin/bash
# Stage 0 (arm64 plan): build tests/arm64 as plain arm64 iOS-simulator binaries, plus macOS arm64 baselines (run on the
# Mac for comparison). Usage: build/mac-build-arm64-tests.sh <srcdir> <outdir>
set -euo pipefail
# x86Sim: elsewhere (Linux) xcrun is build/linux-bin/xcrun: Linux clang + ld64.lld + sdks/ (build/linux-env.sh)
[ "$(uname)" = Darwin ] || PATH="$(cd "$(dirname "$0")" && pwd)/linux-bin:$PATH"
S=${1:?src}; O=${2:?out}; mkdir -p "$O"
SIM="xcrun -sdk iphonesimulator clang -arch arm64 -mios-simulator-version-min=17.0 -O2"
MAC="xcrun -sdk macosx clang -arch arm64 -O2"
for t in hello bench threads signals fp16 fp16v sharestress icstress fusestress clockprobe timerprobe netprobe stackovf aioprobe codefill suspstress; do $SIM -o "$O/$t.sim" "$S/$t.c"; done
# Platforms 1: x86sim aot's builder process (icstress) for tvOS and watchOS runtimes: dyld_sim runs only a main
# executable of its own platform
xcrun -sdk appletvsimulator clang -arch arm64 -mtvos-simulator-version-min=17.0 -O2 -o "$O/icstress-tvos.sim" "$S/icstress.c"
xcrun -sdk watchsimulator clang -arch arm64 -mwatchos-simulator-version-min=10.0 -O2 -o "$O/icstress-watchos.sim" "$S/icstress.c"
xcrun -sdk xrsimulator clang -target arm64-apple-xros1.0-simulator -O2 -o "$O/icstress-xros.sim" "$S/icstress.c"
$MAC -o "$O/bench.mac" "$S/bench.c"
xcrun -sdk iphonesimulator clang -arch arm64 -mios-simulator-version-min=17.0 -O1 -fobjc-arc -framework Foundation -o "$O/cfprobe.sim" "$S/cfprobe.m"
xcrun -sdk iphonesimulator clang -arch arm64 -mios-simulator-version-min=17.0 -O1 -fobjc-arc -framework Foundation -o "$O/threxit.sim" "$S/threxit.m"
xcrun -sdk iphonesimulator clang -arch arm64 -mios-simulator-version-min=17.0 -O1 -fobjc-arc -framework Foundation -o "$O/plist.sim" "$S/plist.m"
xcrun -sdk iphonesimulator clang -arch arm64 -mios-simulator-version-min=17.0 -O1 -fobjc-arc -framework Foundation -o "$O/crashsig.sim" "$S/crashsig.m"
# host/ideagent's attachment fields: a deferred XCTest attachment is read without undefined-key exceptions
xcrun -sdk iphonesimulator clang -arch arm64 -mios-simulator-version-min=17.0 -O1 -fobjc-arc -Wno-deprecated-declarations -framework Foundation -o "$O/ideagent-attachments.sim" "$S/ideagent-attachments.m"
# GitHub issue #264: open_dprotected_np & co. with a bad path (EFAULT, not a fault in the thunk), openat_dprotected_np
xcrun -sdk iphonesimulator clang -arch arm64 -mios-simulator-version-min=17.0 -O1 -fobjc-arc -framework Foundation -o "$O/dprotfault.sim" "$S/dprotfault.m"
# GitHub issue #264: a program's own XNU system calls (svc #0x80, x16 = number; Unity's indirect form)
$SIM -O1 -o "$O/rawsvc.sim" "$S/rawsvc.c"
# GitHub issue #676: pointer authentication (-mbranch-protection=standard's paciasp / retaa, and the PAuth instructions
# written out); pauth.mac runs on the Mac for comparison
PAUTH="-Xclang -target-feature -Xclang +pauth -mbranch-protection=standard -O1"
$SIM $PAUTH -o "$O/pauth.sim" "$S/pauth.c"
$MAC $PAUTH -o "$O/pauth.mac" "$S/pauth.c"
# GitHub issue #846: jumps out of signal handlers, and the signal mask of setjmp / sigsetjmp
$SIM -Wall -O1 -o "$O/sigjmp.sim" "$S/sigjmp.c"
# a signal just before pause()
$SIM -Wall -O1 -o "$O/sigpause.sim" "$S/sigpause.c"
# a signal just before and inside every other blocking call
$SIM -Wall -O1 -o "$O/sigblock.sim" "$S/sigblock.c"
# GitHub issue #885: freeing out-of-line data in 16K pages takes no neighbour with it
$SIM -Wall -O1 -o "$O/oolfree.sim" "$S/oolfree.c"
# GitHub issue #730: file system compressed files (decmpfs) read back their data: libsimshim's stand-in here, APFS on
# the Mac (decmpfs.mac, for comparison)
$SIM -O1 -o "$O/decmpfs.sim" "$S/decmpfs.c" -lcompression
$MAC -O1 -o "$O/decmpfs.mac" "$S/decmpfs.c" -lcompression
# x86sim/dynarmic#7: a 4-byte invalidation inside a cached block that starts on the page before
$SIM -O1 -o "$O/icreach.sim" "$S/icreach.c"
# multiply-adds are rounded once (fused.mac: the Mac's answer)
$SIM -Wall -O1 -o "$O/fused.sim" "$S/fused.c"
$MAC -Wall -O1 -o "$O/fused.mac" "$S/fused.c"
# probes that had no line here (built by hand from their headers' commands)
for t in threadstack smallstack deadname forkstress sigmaskprobe fcntlprobe setattrprobe gheapzero dualbind usr1dfl kparity tsdorder; do $SIM -O1 -o "$O/$t.sim" "$S/$t.c"; done
# GitHub issue #231: a hooking library that rewrites every image's symbol pointers, with libsimshim inserted (the same
# source builds for tvOS and watchOS: -sdk appletvsimulator / watchsimulator)
$SIM -o "$O/shimrebind.sim" "$S/shimrebind.c"
# GitHub issue #231: a stop-the-world GC over many threads, and the library its dyld workers dlopen / dlclose
$SIM -o "$O/gcsuspend.sim" "$S/gcsuspend.c"
$SIM -dynamiclib -install_name @rpath/gcsuspend-lib.dylib -o "$O/gcsuspend-lib.dylib" "$S/gcsuspend-lib.c"
# and darlingserver's interrupt handling: threads suspended while they wait in mach_msg (the handler's stack is kept)
$SIM -o "$O/intrstack.sim" "$S/intrstack.c"
# and the incremental GC's reads: thread_get_state of threads that are not suspended
$SIM -o "$O/getstaterun.sim" "$S/getstaterun.c"
# and its native fault in dyld_sim's loader scan: images whose mach header is not a valid one (gcsuspend-lib.dylib too)
$SIM -Wall -o "$O/dyldscan.sim" "$S/dyldscan.c"
# dyld_sim's functions that libarm64jit replaces, compared with Apple's
$SIM -Wall -o "$O/dyldfuncs.sim" "$S/dyldfuncs.c"
# and its install race: a memory entry of a 16K unit holding 4K pages of other mappings leaves those alone
$SIM -Wall -o "$O/memshare.sim" "$S/memshare.c"
# GitHub issue #439: a memory entry over a ring whose data pages are remapped onto a mirror shares the data pages
$SIM -Wall -o "$O/ringshare.sim" "$S/ringshare.c"
# GitHub issue #375: the message of a deleted mach port knote's last event is still readable by its receiver
$SIM -Wall -o "$O/machlate.sim" "$S/machlate.c"
# GitHub issue #765: a mach port knote (without a buffer, or with its own) waited on by several threads: each message once, with
# its voucher (a message handled twice cost metalhostd a voucher reference: "Voucher port corruption")
$SIM -Wall -o "$O/machdup.sim" "$S/machdup.c"
# and a null-dereference handler that edits the context while a GC suspends and reads the faulting threads
$SIM -Wall -o "$O/sigctxgc.sim" "$S/sigctxgc.c"
# hw.cpufrequency answers as on Apple's simulator: ENOENT in an arm64 process, and a length query does not crash
$SIM -Wall -o "$O/cpufreqprobe.sim" "$S/cpufreqprobe.c"
# proc_pidinfo's platform and UUID of an arm64 program: its own, not arm64host's (installs failed with platform 1)
$SIM -Wall -o "$O/procident.sim" "$S/procident.c"
# xpcproxy_sim runs without the injected libraries, the program it becomes has them
$SIM -Wall -o "$O/proxyinsert.sim" "$S/proxyinsert.c"
xcrun -sdk iphonesimulator clang -arch arm64 -mios-simulator-version-min=17.0 -mcpu=apple-m1 -O1 -o "$O/fp16x.sim" "$S/fp16x.c"
for k in sim mac; do
  if [ $k = sim ]; then sdk=iphonesimulator; tgt=arm64-apple-ios17.0-simulator; else sdk=macosx; tgt=arm64-apple-macos14.0; fi
  xcrun -sdk $sdk clang -target $tgt -O2 -fno-objc-arc -c "$S/objcpart.m" -o "$O/objcpart.$k.o"
  xcrun -sdk $sdk swiftc -target $tgt -O "$S/objcswift.swift" "$O/objcpart.$k.o" -lobjc -o "$O/objcswift.$k"
done
xcrun -sdk iphonesimulator swiftc -target arm64-apple-ios17.0-simulator -O -o "$O/sleepprobe.sim" "$S/sleepprobe.swift"
rm -f "$O"/*.o
ls -l "$O"
