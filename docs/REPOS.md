# x86Sim repositories

Everything lives in the GitHub organization **`x86sim`**. This repo (`x86sim/x86sim`, public) holds our own
code; Darling, dynarmic and metal2vulkan are git submodules under `external/`. Only the repos we change are
**public GitHub forks** in the organization (`darlinghq/*`, `azahar-emu/dynarmic`, `steelbrain/metal2vulkan`, ...);
every other submodule is fetched straight from its upstream. Our work is on branch **`x86sim`**; the upstream default
branch (`main`/`master`) is mirrored unchanged. In the local checkouts, `origin` =
the x86sim fork (SSH for the ones in the first part of the table, HTTPS for the second), `upstream` = the original repo.

| Local path | Repo | Upstream | Upstream base commit |
|---|---|---|---|
| `.` (this repo) | git@github.com:x86sim/x86sim.git (`main`) | (ours) | - |
| `external/darling` | git@github.com:x86sim/darling.git | darlinghq/darling (`master`) | `60ba801d` |
| `external/darling/src/external/xnu` | git@github.com:x86sim/darling-xnu.git | darlinghq/darling-xnu (`main`) | `fa29287a` |
| `external/darling/src/external/darlingserver` | git@github.com:x86sim/darlingserver.git | darlinghq/darlingserver (`main`) | `89751e64` |
| `external/darling/src/external/libkqueue` | git@github.com:x86sim/darling-libkqueue.git | darlinghq/darling-libkqueue (`master`) | `b0795a2e` |
| `external/darling/src/external/iokitd` | git@github.com:x86sim/darling-iokitd.git | darlinghq/darling-iokitd (`master`) | `5549ac4c` |
| `external/darling/src/external/libplatform` | git@github.com:x86sim/darling-libplatform.git | darlinghq/darling-libplatform (`master`) | `5a3e5b52` |
| `external/darling/src/external/libpthread` | git@github.com:x86sim/darling-libpthread.git | darlinghq/darling-libpthread (`master`) | `f07f265b` |
| `external/darling/src/external/dyld` | git@github.com:x86sim/darling-dyld.git | darlinghq/darling-dyld (`main`) | `63f667cf` |
| `external/darling/src/external/libunwind` | git@github.com:x86sim/darling-libunwind.git | darlinghq/darling-libunwind (`main`) | `a91da1a0` |
| `external/darling/src/external/objc4` | git@github.com:x86sim/darling-objc4.git | darlinghq/darling-objc4 (`master`) | `1a12df76` |
| `external/darling/src/external/sqlite` | git@github.com:x86sim/darling-sqlite.git | darlinghq/darling-sqlite (`master`) | `3472e256` |
| `external/metal2vulkan` | git@github.com:x86sim/metal2vulkan.git | steelbrain/metal2vulkan (`master`) | `246bac56` |
| `external/dynarmic` | git@github.com:x86sim/dynarmic.git | azahar-emu/dynarmic | - |
| `external/idroid` | git@github.com:x86sim/iDroid.git | tiann/iDroid (`main`) | `d88e53e` |
| `external/darling/src/external/foundation` | https://github.com/x86sim/darling-foundation.git | darlinghq/darling-foundation (`master`) | - |
| `external/darling/src/external/corefoundation` | https://github.com/x86sim/darling-corefoundation.git | darlinghq/darling-corefoundation (`master`) | - |
| `external/darling/src/external/swift` | https://github.com/x86sim/darling-swift.git | darlinghq/darling-swift (`master`) | - |
| `external/darling/src/external/libxpc` | https://github.com/x86sim/darling-libxpc.git | darlinghq/darling-libxpc (`master`) | - |
| `external/darling/src/external/xcbuild` | https://github.com/x86sim/xcbuild.git | darlinghq/xcbuild (`master`) | - |
| `external/darling/src/external/nghttp2` | https://github.com/x86sim/darling-nghttp2.git | darlinghq/darling-nghttp2 (`master`) | - |
| `external/darling/src/external/metal` | https://github.com/x86sim/darling-metal.git | darlinghq/darling-metal (`main`) | - |
| `external/darling/src/external/cocotron` | https://github.com/x86sim/darling-cocotron.git | darlinghq/darling-cocotron (`master`) | - |
| `external/darling/src/external/dynarmic` | https://github.com/x86sim/dynarmic.git (`darling`) | darlinghq/dynarmic | - |
| `external/darling/src/external/swift/overlays/AssetKit/vendor/AssetKit` | https://github.com/x86sim/AssetKit.git | joshuaswarren/AssetKit (`main`) | - |

The second part of the table is darling's submodules that use one of our forks by HTTPS. darling-foundation,
darling-corefoundation and darling-swift carry code changes of ours; darling-libxpc, xcbuild, darling-nghttp2 and
darling-metal only change their own `.gitmodules` (their submodules point at the upstreams); darling-cocotron's
`x86sim` branch holds only merges of upstream (the same tree as upstream `master`), but darling pins one of those
merge commits, which only the fork has. darling's `src/external/dynarmic` is not built (see *Upstream sync
2026-12-11*). AssetKit carries our actool 27.2 parity work (tvOS brand assets, Icon Composer, color spaces, ...);
darling-swift can build it as a private catalog writer (`DARLING_ASSETKIT`, off in x86Sim's builds: nothing uses it),
and `tools/dev/actool` (`x86sim dev`'s actool) takes it by SwiftPM at the commit in its `Package.swift`.

iDroid (`external/idroid`, GPL-3.0) is the stand-in for XNU that retail devices run Apple's iPhone firmware on
([RETAIL.md](RETAIL.md)). Its `x86sim` branch ports `ikernel` to x86-64 hosts: guest code runs under
`external/dynarmic` (`kernel/jit.cpp`, built in with `-DIDROID_DYNARMIC`; `kernel/jit_fp16.cpp` comes from
`linux/arm64jit/fp16.cpp`), and `--jit-cache` saves translations. iDroid's own contribution rules (DCO sign-off, its
clean-room policy) apply to changes sent to tiann/iDroid, not to this branch. The retail build also needs dynarmic's
`x86sim-retail` branch (`x86sim` plus `Jit::ResetSharedLockInChild`: a fork child re-creates the translation lock its
parent held across fork). Nothing libarm64jit uses changes there; merge it into `x86sim` before pushing this repo.

metal2vulkan is dual-licensed GPL-2.0-or-later OR LGPL-3.0-or-later; LICENSE files are kept.

The dev toolchain (`x86sim dev`, core `dev/` and `tools/dev/`) derives from joshuaswarren/omarchy-apple-dev (MIT,
`tools/dev/LICENSE`) and is not a submodule: `tools/dev/UPSTREAM.toml` records the upstream commit it matches and where
each upstream path lives here. Upstream is compared by hand; no job or `repos` command follows it.

In the top-level darling `.gitmodules` (branch `x86sim`) the submodules in the first part of the table point at
their `x86sim` forks by SSH and those in the second part by HTTPS; every other one points at its upstream by HTTPS
(`https://github.com/darlinghq/<name>.git`, or wherever the upstream lives), never by a relative URL: `../<name>.git`
resolves against our fork's origin, i.e. the x86sim organization. The same holds for the submodules of our forks (dynarmic's, xcbuild's, darling-metal's, ...). To change
a submodule that is not forked yet: fork it into the organization, give it an `x86sim` branch and point the URL at the
fork by SSH. Push a modified submodule's `x86sim` branch before the parents that point at it (innermost first:
e.g. darling-xnu, then darling, then this repo); `git push --recurse-submodules=check` refuses otherwise.

Forks kept without an `x86sim` branch, because something outside this repo uses them: `xtool` (our
`omarchy-platforms` branch, pinned in `tools/dev/pins.toml`), `darwin-tools-linux-llvm` (our `v*-x86sim.*` toolset
releases, which that xtool branch downloads) with its `llvm-project`, and dynarmic's submodules (`biscuit`, `Catch2`,
`fmt`, `mcl`, `oaknut`, `robin-map`, `xbyak`, `zycore-c`, `zydis`): darlinghq/dynarmic is a fork of ours and its
`.gitmodules` still names those x86sim copies, so upstream Darling's recursive clone needs them.

Two more forks are not submodules. **`swift`** (swiftlang/swift): its `x86sim` branch is swift.org's release tag plus
x86Sim's commits, and its workflow publishes the `swift-frontend` that `x86sim dev` installs (`[swift_frontend]` in
`tools/dev/pins.toml`, release `swift-<version>-x86sim<N>`); it follows swift.org's releases, not `main`.
**`omarchy-apple-dev`** (joshuaswarren/omarchy-apple-dev) is archived: it held the toolchain's work before
`x86sim dev` took it over (`tools/dev/UPSTREAM.toml` records the upstream commit it was last compared with).

**`reims-vgpu`** (steelbrain/reims-vgpu) is kept as it is upstream, without changes of ours, so that the source of what the
AppImage ships stays available: `build/retail.sh` builds from upstream at the commit in iDroid's `gpu/sources.lock` and
takes the guest's Metal driver from an iDroid release. When either moves, sync the fork and tag the new commit in it
(`x86sim-<date>` for what we build, `idroid-<version>` for the release's).

Two forks are not submodules. **`vrooom`** (`git@github.com:x86sim/vrooom.git`, default branch `x86sim`; upstream
`https://github.com/google/vrooom.git`, `main`) is the CPU Vulkan driver behind the GPU setting `vrooom`
([METAL.md](METAL.md#gpu-selection)): `build/vrooom.sh` fetches the commit it pins, so a change there takes effect here
when `VROOOM_COMMIT` moves. The other is **`mesa`** (`git@github.com:x86sim/mesa.git`, default branch `x86sim`), Mesa's
Dozen driver (Vulkan on Direct3D 12, `src/microsoft/vulkan`), the only GPU Vulkan driver under WSL 2 (#362). Mesa's
upstream is on freedesktop's GitLab (`https://gitlab.freedesktop.org/mesa/mesa.git`), which GitHub cannot fork, so the
repository is a plain one: `main` mirrors upstream's `main` unchanged and `x86sim` holds our Dozen commits on top of
upstream `2cae751`. In a local checkout `origin` is the fork and `upstream` GitLab. Nothing in this repo builds it
yet; a WSL 2 host builds the Vulkan driver alone and points the loader at it:

```sh
meson setup build --prefix=$PWD/install --buildtype=release -Dvulkan-drivers=microsoft-experimental \
  -Dgallium-drivers= -Dplatforms= -Dopengl=false -Dgles1=disabled -Dgles2=disabled -Dglx=disabled -Degl=disabled \
  -Dgbm=disabled -Dllvm=disabled -Dmicrosoft-clc=disabled -Dvalgrind=disabled -Dlibunwind=disabled \
  -Dvulkan-layers= -Dtools= -Dbuild-tests=false
ninja -C build install
# for the boot (and the hub that boots phones): mtlvk then lists Dozen as a GPU
export VK_ADD_DRIVER_FILES=$PWD/install/share/vulkan/icd.d/dzn_icd.x86_64.json LD_LIBRARY_PATH=/usr/lib/wsl/lib \
  dzn_enable_8bit_loads_stores=true
```

Mesa's own rules for AI-written code apply to its commits, not this repo's (Mesa's `AGENTS.md` and
`docs/submittingpatches.rst`): the trailer is `Generated-by: LLM` (or `Assisted-by: LLM`), never `Co-Authored-By` and
never the model's name. An agent never opens a merge request or comments on Mesa's GitLab; sending a change upstream
is a person's own submission, in their own words. Several Mesa drivers (Asahi, Nouveau, Panfrost, Imagination,
Intel's `jay` compiler) take no AI-written changes at all.

## Commits on `x86sim`

The lists below are the first commits of each fork's `x86sim` branch, kept for orientation; the branches have many
more since. `git log <upstream default branch>..x86sim` in a fork is the current list, and `git submodule status` in
this repo the commits it pins.

### darling
- `674c357c` Point submodules at absolute URLs; use designgears private forks for x86Sim-modified ones
- `59e024cd` mldr commpage: set kCache64 cache line size bit
- `53e5b414` Update submodules to x86Sim branches
- `b6e14cd8` Update xnu: file flags, fsctl, O_SYMLINK reopen, simulator host version

### darling-xnu
- `8a27b13` Simulator host: kern.osproductversion reports macOS 26.4 to iOS simulator processes; PROC_PIDPATHINFO returns 0
- `1dcf807` openat O_SYMLINK: reopen regular files and directories with real access instead of O_PATH
- `fd1345e` fsctl/ffsctl: implement the APFS requests the iOS simulator uses (ENOTTY otherwise)
- `988c6f3` File flags: persist chflags flags in an xattr, report them in stat/getattrlist; getattrlist volume-attribute and dir/file packing fixes
- `a340593` IOSurface/memfd: add x86Sim memfd syscall 599
- `1d0e910` Code signing: csops and mac_syscall emulation
- `833ad1d` Networking: PF_ROUTE/rtnetlink, socket options, ioctls, EVFILT_SOCK state (ports willi/darling-xnu#7, #8)
- `e95ba1c` Workqueue, ulock/psynch and thread reuse; TSD, sim-compat and signal fixes (ports willi/darling-xnu#26)
- `01198bc` kevent: workloops, cooperative pool and kevent_qos support
- `0324091` Mach memory entries and VM traps (mmap/madvise)
- `96da44b` File system: getattrlist, statfs, fsgetpath, fcntl locks, xattrs, guarded fds
- `e3f6bab` Syscalls and sysctls: misc additions and build wiring

### darlingserver
- `85861be` Semaphores: reference-count dtape semaphores (ports willi/darlingserver#6)
- `d6d86a1` Mach memory entries and VM map support
- `7361305` kqchan: kevent channel fixes for workloops and cooperative pool
- `da5b066` Exceptions and host ports: mach_exc, ux_handler, host/task special ports
- `843c107` Threads, S2C, timers and IPC: thread lifetime/reuse, dying threads, timer calls (ports willi/darlingserver#10)

### darling-libkqueue
- `42ba5e2` EVFILT_SOCK: socket filter driven by libsystem_kernel connect/shutdown hooks (ports willi/darling-libkqueue#5)
- `722099d` Machport/vnode filters, knote locking and sim exports for kevent workloops

### mesa
- `a9f53aa0e11` dzn: expose demote, terminate, workgroup memory zeroing and the Vulkan memory model
- `321c2cabfc0` dzn: image robustness and VK_EXT_robustness2's nullDescriptor
- `158034132ee` dzn: VK_EXT_extended_dynamic_state and VK_EXT_extended_dynamic_state2
- `0f25e274ec5` dzn: keep the driver's compiled pipeline states on disk
- `64f3f9ddd02` dzn: dualSrcBlend, one dual-source attachment
- `75bcd63db6a` dzn: key a variant's stencil masks on its dynamic stencil test and ops
- `e5b20b439e1` dzn: VK_KHR_shader_quad_control and VK_KHR_shader_maximal_reconvergence

### Others (one commit each)
- darling-iokitd `6484b92` IOKit: IOProviderClass matching, IOServiceGetMatchingService, EGL default display for IOSurface
- darling-libplatform `8c8cab3` Export string/memory functions (memset etc.) for the iOS simulator runtime
- darling-libpthread `b53853c` Cooperative thread pool support for Swift concurrency; sim-compat exports
- darling-dyld `c98ef6c` Set ALLOW_LIBRARY_INTERPOSING so newer dyld_sim keeps __interpose tuples
- darling-libunwind `d4b2749` Disable relative lookup tables (clang 23) that bundled ld64 cannot link
- darling-objc4 `9927f0a` Do not pass -DNDEBUG: objc4 always defines OBJC_IS_DEBUG_BUILD=1
- darling-sqlite `999dc2c` sqlite3_serialize (SQLITE_ENABLE_DESERIALIZE) and sqlite3_exec_b for update_dyld_sim_shared_cache
- metal2vulkan `a980409` Translator fixes: global bindings, front_facing bool builtin, no uvec4 units for 16-byte leaves (tests with changed goldens marked `#[ignore]`)

## Clone

```sh
git clone git@github.com:x86sim/x86sim.git && cd x86sim
make submodules     # external/darling and external/dynarmic (recursive, x86sim branches), external/metal2vulkan
# our Darling submodules are checked out detached at the x86sim commits; to work on them:
for d in xnu darlingserver libkqueue iokitd libplatform libpthread dyld libunwind objc4 sqlite; do
  git -C external/darling/src/external/$d checkout x86sim
done
git -C external/darling checkout x86sim; git -C external/metal2vulkan checkout x86sim
```

## Committing further work

1. In the submodule: commit on `x86sim`, `git push origin x86sim`.
2. In `external/darling`: `git add src/external/<name> && git commit && git push origin x86sim`.
3. In this repo: `git add external/darling` (or `external/metal2vulkan`), commit, push `main`.

After `.gitmodules` changes in an existing checkout run `git submodule sync --recursive`.

## What x86Sim builds of Darling

`make submodules` and CI fetch through `build/submodules.sh`, which leaves out the nested submodules no build step reads:
darling's `src/external/dynarmic` (not built: `WITH_DYNARMIC`) and `xcbuild` (its `add_subdirectory` is commented out),
the Swift overlays' sources (`swift-foundation`, `swift-cmark`, `swift-crypto`, `swift-log`, `swift-runtime-headers`,
`OpenSwiftUI`, `OpenAttributeGraph`, `OpenCombine`, `OpenCoreGraphics`, `OpenObservation`, `OpenRenderBox`,
`swift-system`, `swift-argument-parser`) and darling-swift's AssetKit vendor dir, `Quesa` (QuickDraw 3D, built only for `DARLING_PPC`), darling-metal's `deps/indium` (Metal is off), darling-nghttp2's `third-party`
(only `lib/` is built), and dynarmic's `catch`, `biscuit`, `oaknut` and zydis's own `zycore` (tests off; x86-64 only).

`build/darling-options.sh` gives Darling's CMake options (the Makefile and the release build use it). Nothing in
x86Sim, its boot or `x86sim dev` uses what they leave out, which is also not shipped in the AppImage:

- `COMPONENTS=cli,gui_frameworks,gui_stubs`: Darling's `stock` without Python 2.7 (with pyobjc), Ruby and Perl (about
  235 MB installed). CocoaPods runs on its own Ruby, lldb on a Linux Python.
- `DARLING_OMIT_UNITS` (our fork): libressl 2.2.9, 2.5.5 and 2.6.5 (Darling's own note: used by nothing it builds),
  vim, bind9, openssh, groff, man, screen, nano, mail_cmds, cups and dbuskit.
- `DARLING_APPS=OFF` (our fork): TextEdit, Console, Chess, iTerm, System Preferences and its panes.
  `DARLING_HOST_TESTS=OFF` (our fork): the host tests of Darling's build tools.
- `SWIFT_TOOLCHAIN=OFF`, `DARLING_ASSETKIT=OFF`: no Swift overlays (their submodules are not fetched). Without them
  Darling has no Combine.framework, as before: a build machine never had the Swift toolchain they need.

The gui and stub frameworks stay: Cocotron's AppKit (which `x86sim dev` runs macOS tools on) links UIFoundation and
other stubs, and the prebuilt Swift overlays link them too.

## Pulling upstream into x86sim

```sh
cd <repo>
git remote add upstream https://github.com/darlinghq/<name>.git   # if missing
git fetch upstream
git checkout x86sim
git merge upstream/<main|master>        # or rebase, if history is still private-only
git push origin x86sim
git push origin upstream/<main|master>:refs/heads/<main|master>   # keep the mirror branch current
```
For the top-level darling, after merging upstream re-check `.gitmodules` (new upstream submodules
come in with relative URLs and must be made absolute, to the upstream: `https://github.com/darlinghq/<name>.git`)
and our submodule pointers.

Merge, don't rebase, once `x86sim` is pushed: this repo's history pins submodule commits by SHA, and a rebased
`x86sim` leaves them unreachable (`x86sim repos upstream-sync --apply` rebases; use its dry run for the report only).
After a merge, check our own lines survived (`git diff -U0 <base> <ours>`: every `+` line still in the tree) and
the lines upstream deleted in files we changed: git drops a base line upstream removed without a conflict even when
our code relies on it (libkqueue's `kqueue_closed_fd` lost its four deletes that way). Picked upstream commits can
bump submodule pointers without moving the checkouts; `git submodule status` shows `+` for those, and a later
`commit -a` would record the old checkout again.

### Upstream sync 2026-11-10

Upstream Darling became very active (2026-11-06..09: arm64 Linux hosts, launcher hardening, many fixes). darling,
darling-xnu and darlingserver were not merged: upstream xnu and mldr call darlingserver RPCs ours lacks (code
signing, file refs, pthread cancel, system config, platform identity), xnu moves libkqueue into libsystem_kernel,
and the launcher hardening breaks the userns mode (`setgroups` EPERM) and drops darlingserver's `X86SIM_*` and
`DSERVER_*` environment. Fixes that need none of that were cherry-picked (`-x`, so `git log --grep 'cherry picked
from'` lists them):
- **darlingserver** (19): SIGPIPE from dead clients, task_info on dying tasks, truncated datagrams dropped, a reply
  failing for one destination dropped, reply-push pipe closed, descriptor index checks, fork() woken only by its
  fork child's check-in (plus EINTR retry), psynch_cvwait timeout saturation, thread_get/setstatus, fd soft limit,
  physical core count, small duct-tape stubs.
- **darling-xnu** (37): psynch generation numbers and errno, recvfrom flags, lstat, thread_switch without the 1 ms
  sleep, clock_gettime through the host vDSO, signal re-raise on the faulting thread (not the process group),
  signals on threads without a server connection, spawn's CLOEXEC_DEFAULT sparing Darling's descriptors, fork
  failure, pselect timespec, SO_SNDTIMEO, ptrace, vchroot host symlinks, statfs/semctl/futimes/fclonefileat, sysctls.
- **darling** (39): mldr RPC socket and lifetime-pipe placement, CPUID capability bits from the right registers,
  read-only commpage, thread stack guards, segment tail pages, launchd job fixes and XPC opcode-0 routines,
  shellspawn (taken whole up to 40887b5d8, before it waits for the system configuration), wrapgen vector registers,
  libm exp10, clang/MIG/DESTDIR build fixes. CTest stays off (its `test` target collides with shell_cmds').
Merged from upstream: metal2vulkan (all, up to steelbrain's cf06855ac), libkqueue (all but 64f45f2, which needs xnu's signal watch), iokitd
(power assertions, registry/MIG fixes; our no-EGL IOSurfaceRoot, IO master port and MIG deallocate kept; no platform
identity), libxpc, libplatform (AVX2 string routines), libpthread, libunwind, objc4 (now a release build), sqlite,
dyld up to b15ee64 (the hardened-runtime commits after it need xnu's system config and sealing calls).

### Upstream sync 2026-12-11

Every fork with an `x86sim` branch merged its upstream's default branch, darling, darling-xnu and darlingserver
included (the 2026-11-10 blockers are gone: darlingserver now has the RPCs xnu calls, and upstream's launcher leaves
`setgroups` alone in an unprivileged userns and passes the `X86SIM_*` / `DSERVER_*` environment through). Checked by
building the release AppImage from the merged trees and booting an iPhone 17 Pro (iOS 27.2) to its home screen,
compared with v0.12.8 on the same machine: the same home screen, no crashes. Every fork's mirror branch is synced.
Points to know:
- Merges that git called clean still defined things twice where both sides had added them: xnu's `kern.bootargs`,
  libpthread's `_pthread_workqueue_add_cooperativethreads` (ours kept: upstream's refuses without `__workq_newapi`) and
  `pthread_install_workgroup_functions_np` (upstream's), libplatform's `_platform_memcmp_zero_aligned8` (upstream's),
  and xnu's `os_channel_attr_*` / `openat_authenticated_np` (upstream's; our simcompat stubs dropped). A build is the
  check for those.
- darlingserver: our shared-entry pruning instead of upstream's sweep; both sides' `host_create_mach_voucher` RPC
  kept once at its old place, so no RPC number moved. xnu: upstream's split of Darling's libkernel callbacks
  (`__darling_libkernel_init`, set by darling-Libsystem); `kernel_control.c` without `nosigpipe_created` (our
  SO_NOSIGPIPE table keys each descriptor by its socket's cookie).
- libkqueue: our `KNFL_PARKED` moved to 0x80 (upstream's `KNFL_LATE_EVENT` took 0x20).
- metal2vulkan: upstream reimplemented our handles in untyped argument buffers; reads through a literal `inttoptr`
  (a buffer a function constant removed) ported onto it; `SEMANTICS_VERSION` 2447.
- darling-icu keeps its ICU data (`icudt78l.dat.xz`) in Git LFS on darlinghq's own server: its `.lfsconfig` sets
  `lfs.url = https://git-lfs.darlinghq.org/lubos/darling-icu`, so GitHub's LFS endpoint never has the objects. A
  checkout needs the LFS filter (`git lfs install` before `git submodule update`, as build.yml does); without it the
  file is a 132-byte pointer and Darling's build fails unpacking it ("File format not recognized").
- New upstream submodules point at their upstreams (Chess, iterm, moira, multiversal, OpenSwiftUI,
  OpenAttributeGraph, OpenRenderBox, OpenObservation, OpenCoreGraphics, swift-log, swift-runtime-headers). darling's
  `src/external/dynarmic` (not built: `WITH_DYNARMIC` is off) pins darlinghq/dynarmic's d81542f3, our dynarmic plus
  three commits that route LSE atomics through a compare-exchange callback; it is on x86sim/dynarmic's `darling`
  branch, not merged into `x86sim` (arm64jit's code generation and JIT cache would change with it).

### metal2vulkan upstream sync 2026-12-13

x86sim/metal2vulkan merged steelbrain's `master` at cf06855ac (125 commits; merge `32621de6`). Checked by the
translator's, runtime's, validation's and conformance's tests, the runtime's device tests on the RTX 5090, RADV and
lavapipe, `mtlvk selftest`, and an iPhone 17 Pro (Settings, Photos, tests/metal's mtlprobe, a framebuffer-fetch
program), each compared with the previous pin (`de040ff8`). Points to know:
- Upstream took our idle trim (`Device::forget_idle_contents`) and the MoltenVK event-semaphore device test, and went
  on with them: the trim's entries take their use's time from the caller, and a command buffer that has not retired
  holds its contents. Our copies were the ones it took, so the files are upstream's now.
- `CommandBuffer::retained_shared_ranges` (ours) ported onto upstream's coherence ranges, which now count the blocks
  a command buffer declares read; its device test takes a `Label` row as upstream's helpers now ask.
- `SEMANTICS_VERSION` 2455 (above ours, 2447, and upstream's, 2454).
- Upstream's coherent colour reads through `VK_EXT_shader_tile_image` need a feedback-loop device that reports
  coherent tile-image reads; neither the RTX 5090 nor RADV offers the extension.

### Upstream sync 2026-12-17

Every fork with an `x86sim` branch merged its upstream's default branch again: darling (1417 commits, darlinghq
`fe4c0076e`) and its forks (xnu 174, darlingserver 111, libkqueue 19, iokitd 6, libplatform 11, libpthread 8, dyld 28,
objc4 19, foundation 56, corefoundation 55, swift 217, libxpc 49, metal 34, cocotron 510), metal2vulkan (665, steelbrain
`2868a1c5a`), and dynarmic took upstream Darling's work from its `darling` branch (darlinghq/dynarmic `c67ac6f4`).
Every mirror branch is synced; darling-metal's, darling-swift's and darling-cocotron's were reset to upstream (they held
only GitHub's "sync fork" merges). Checked by the full Darling build, an iPhone 17 Pro (iOS 27.2) booted to its home
screen, Settings / Photos scrolled, the visionOS device to its home, and the arm64 zero-crash gate (all checks but
General > About through `prefs:`, which Apple's CoreSimulatorBridge refuses with LaunchServices' error 115, and Google's
results page). Points to know:
- darlingserver: upstream's real work-interval object refused UIKit's frame-pacing interval (`CA_CLIENT` without
  `UNRESTRICTED`: EPERM), so every app aborted on its first scroll ("Failed to create work interval"). Now as macOS 27
  answers an unentitled process (checked on the Mac): `CA_CLIENT` needs no entitlement, every other type does, and a
  valid auto-join / deferred-finish request is kept as flags (XNU without auto join). `thread_policy_set` records
  `THREAD_TIME_CONSTRAINT_POLICY` as a real-time thread, as XNU lets only those join a COREAUDIO interval
  (`os_workgroup_join` of an `AudioWorkIntervalCreate` workgroup).
- xnu: ours kept for the workqueue / workloops, posix_spawn, csops, iopolicysys, getattrlist and fstatfs; upstream's
  taken for `work_interval_ctl` (a darlingserver RPC now), OFD and timed fcntl locks, several `proc_pidinfo` flavours,
  `kern.bootargs` and the simcompat stubs it now implements. darlingserver's RPCs keep their numbers (upstream's 22 new
  ones after ours); our memory flag moved to `1 << 3`. libkqueue receives Mach messages into the caller's data area,
  with our per-knote buffer (#375) where there is none.
- darling: openpam stays at `ae37321` (upstream's pam_modules 217.100.6 doesn't build its `SharedMem.m`);
  `libsystem_containermanager` (re-exported by libSystem now) has an ld64 `-dylib_file` entry and the SDK's link. New
  upstream submodules swift-system and Quesa are not fetched (`build/submodules.sh`); unar is built (component
  `system`). darling-iokitd: upstream's create selector (no surface made). darling-swift: upstream's async
  `URLSession.data(for:)`, our `data(from:)` on it; a duplicate `URL(filePath:)` git had merged in was dropped.
- `proc_pidinfo`'s platform and UUID (`PROC_PIDPLATFORMINFO`, `PROC_PIDUNIQIDENTIFIERINFO`) come from darlingserver's
  record now (upstream's). mldr filled that record with arm64host's identity (macOS) instead of the arm64 program's, so
  containermanagerd named every new app's data container after its bundle id and installs failed with
  `INVALID_CONTAINER_OBJECT` until darling#24 / darling-xnu#20. `tests/arm64/procident` checks it.
- dynarmic: LSE atomics carry their location (a compare-exchange callback without fastmem; libarm64jit's fastmem path
  is unchanged), FRINT32/64, hint callbacks and PAuth (opt-in). libarm64jit's `kCodegenVersion` is 0x4c: every phone
  translates its caches again once.
- metal2vulkan: upstream took our dma-buf textures in place (`Backing::OverImport`), our target-over-buffer reads and
  viewport depth range. Our local reads are gone: upstream's feedback loop needs `dynamicRenderingLocalRead` and orders
  a pixel's own reads with a by-region barrier inside the rendering; our split of fetching list draws rides it. A
  layered or multisampled pass's fetching draw through the loop is now unordered within the draw (METAL.md).
  `SEMANTICS_VERSION` 2470. mtlvk's `fetch_form` follows the new capabilities.

### Darling upstream sync 2026-12-21

darling and twelve of its forks merged their upstreams' default branches (merge commits, `--no-ff`): darling (393
commits, darlinghq `3f451effd`), darling-xnu (26), darlingserver (16), darling-libkqueue (4), darling-cocotron (163),
darling-metal (37), darling-libxpc (9), darling-swift (65), darling-corefoundation (3), darling-foundation (24),
darling-dyld (4), darling-libplatform (1) and darling-sqlite (1). metal2vulkan, dynarmic and the toolchain's
llvm-project are not part of it. Checked by Darling's release build, x86sim's CI AppImage of the stack, and an iPhone
18 Pro (iOS 27.2, WSL 2) against main's CI AppImage with only the Darling tree swapped: the same boot time to the home
screen (main 38.0 / 40.0 / 42.1 s, the merge 37.8 / 40.0 / 40.0 s), Settings scrolls, an app installs and launches,
#765's cold-Metal-cache launch draws with no trap 5 of 5, a WebGL page draws, and tests/arm64's hello, rawsvc,
deadname, machlate and machdup (knote and own), tests/ax's lookup_e2e and testkit_e2e and tests/launch/insert.sh pass.
Points to know:
- One way: the launcher now makes a prefix's var (and tmp) a link to private/var, as on macOS, also in an existing
  prefix. An older x86Sim refuses such a prefix ("not an initialized Darling prefix"): a phone booted with this Darling
  needs its prefix made again before an older x86Sim boots it.
- Prefixes take the modes of the image's directories. A Darling tree installed with group-writable directories (an
  install under umask 002) makes prefixes whose LaunchDaemons launchctl refuses ("dubious permissions"): a
  `darling shell` container then loads no job and times out waiting for shellspawn. The release build and CI install
  with 755.
- darling-swift: the QuartzCore, Accelerate and simd overlays are built from source only with the Swift toolchain;
  without it (x86Sim's build) the prebuilt ones are installed again, which the other prebuilt overlays load.
- darlingserver: x86sim/darlingserver#9 (the interrupt handler's stack), merged before but not pinned until now, comes
  with this pin; its microthread host tests build again.
- Shared anonymous memory: upstream backs `mmap(MAP_SHARED|MAP_ANON)` with a memfd that libsystem_kernel registers
  with darlingserver (`register_shared_memory`), and forked tasks inherit the registrations. Taken, on our shared-entry
  design: the memfd joins darlingserver's inode table, so a memory entry of such memory (MTLSimDriver's MTLBuffers)
  shares it without a copy and remap. It is created sealable and sealed `F_SEAL_SHRINK` like our own memfds (mtlvk's
  udmabuf import). Upstream's `unregister_shared_memory`, an RPC on every munmap, `MAP_FIXED` mmap and mseal, is not
  taken: arm64jit sends nearly every guest mmap and free through those, and our lookups already check for stale ranges
  and prune them in the background.
- Not taken from upstream: named entries of a shared file mapping sharing the file (darlingserver 4953d8e; our
  descriptor table is keyed by memfd inode, so file mappings keep their snapshot), posix_spawn returning after the
  child's check-in (darling-xnu 571d1a8b, written against upstream's posix_spawn; ours is kept) and upstream's
  workloop table behind `kqueue_workloop_ctl` (ours accepts it; the workloops are our kevent_qos.c emulation).
- `mk_timer_arm_leeway` (Mach trap 95) keeps ours: upstream's reads its arguments in another order than XNU's
  `(name, flags, expire_time, leeway)`.
- Upstream's Sandbox policy (`sandbox_policy.c`: extension tokens, the applied-profile state) replaces our two answers;
  `sandbox_passthrough_access` (call 12), which cfprefsd needs, is added to it.
- libkqueue keeps the descriptors behind a kqueue in Darling's internal range (>= 1000, close-on-exec), ours too
  (sigtap, EVFILT_SOCK, the vnode watches).
- New upstream submodules: tinyusdz (ModelIO's USD reader; built) and swift-argument-parser (only with the Swift
  toolchain; not fetched, build/submodules.sh). openpam stays at `ae37321`.

### Darling upstream sync 2026-12-25

darling and fourteen of its forks merged their upstreams' default branches (merge commits, `--no-ff`, branches
`t3/upstream-2026-12-25`): darling (2979 commits, darlinghq `214cda2bf`), darling-xnu (142), darlingserver (84),
darling-libkqueue (35), darling-cocotron (582), darling-foundation (486), darling-swift (377), darling-corefoundation
(144), darling-metal (140), darling-dyld (32), darling-libxpc (26), darling-objc4 (9), darling-iokitd (5),
darling-sqlite (4) and darling-libplatform (2). darling-libpthread, darling-libunwind, darling-nghttp2 and xcbuild had
nothing new. The sync of 2026-12-23 (`t3/upstream-sync-2026-12-23`) had never been merged into `x86sim`; each fork
merged it first. darling-xnu#33 and darlingserver#18 (with #19), merged into `x86sim` meanwhile, come with this pin.
Points to know:
- Upstream now has its own versions of much that x86Sim does. Where both exist ours is kept and upstream's second copy
  is not taken: getattrlist/setattrlist, fsgetpath and openbyid_np (not upstream's `id_paths`, noted on every stat, nor
  `fsgetpath_ext`), access_extended, persona, memorystatus_control, madvise, the workqueue (workq_kernreturn.c),
  PF_ROUTE sockets (ours: route.c, rtnetlink.c; upstream's go through darlingserver, route_socket.c), the interface
  property ioctls (SIOCGIFFUNCTIONALTYPE, ...), libkqueue's EVFILT_SOCK (ours: socket.c; not upstream's sock.c nor
  xnu's `_tcp_state_4libkqueue`) and EVFILT_VNODE (ours under DARLING; upstream's shared inotify instance is the
  `!DARLING` code, and the hooks platform.c and knote.c call for it are stubs for ours). darlingserver keeps upstream's
  route-socket calls, which nothing calls.
- Still not taken: `unregister_shared_memory` (see 2026-12-21), nor its new xnu side (`forget_shared_memory`,
  `__darling_note_shared_memory`).
- Taken from upstream: F_SETCONFINED/F_GETCONFINED (were accepted and ignored), LOCAL_PEERCRED, NECP descriptors and
  the `com.apple.netsrc` control through darlingserver (NECP was ENOSYS), SO_NWRITE, the strict open flags
  (O_NOFOLLOW_ANY, O_RESOLVE_BENEATH, AT_SYMLINK_NOFOLLOW_ANY; our dataless retry stays on the plain path), EV_EOF of
  EVFILT_WRITE after SHUT_WR, the sandbox passthrough check (call 12), `kern.iossupportversion`, `kern.num_taskthreads`
  and the workqueue limits, `net.inet.udp.maxdgram` (moved into our sysctl_net.c), the main thread's QoS in
  bsdthread_register (upstream's code replaces ours, which did the same), darlingserver's `_rerunRequested` (replaces
  our reschedule of any pending call in `doneWorking`; the claim in `Server::scheduleThread()` stays) and its
  `unlimitedThreads` work queue (combined with our inline owner wakeup).
- New upstream submodules: astc-encoder (libate), darling-highway, darling-libjxl and darling-skcms, by absolute URL.

Checked by darlingserver's host tests (`tests/run-host.sh`: 28 of 29; `voucher_ledger` does not build on either branch),
libkqueue's `test/run-dup-close-host.sh`, and x86sim CI's AppImage of the stack on an iPhone 17 Pro (iOS 27.2, WSL 2):
home screen after 23.4 s, the 59 tests/arm64 programs (only hello, icreach, procident, shimrebind and stackovf non-zero,
as on v0.20.0), Settings, Calendar, Maps, Photos and Safari draw, and darling-xnu's `vm-protect-set-maximum.c` in the
phone says ok four times. libkqueue's `test/run-proc-track-host.sh` hangs: upstream's newer test expects EV_ADD|EV_ENABLE
on an existing knote to modify it (upstream's kevent_copyin_one does), ours only enables it (timers excepted).


### Darling upstream sync 2026-12-25, second

Upstream pushed more the same day; darling and fourteen forks merged their upstreams' heads again (merge commits,
branches `t3/upstream-2026-12-25b`): darling (729 commits, darlinghq `43a656ab0`), darling-cocotron (437),
darling-swift (165), darling-foundation (62), darling-metal (54), darling-corefoundation (41), darling-xnu (36),
darling-dyld (22), darlingserver (16), darling-iokitd (12), darling-libxpc (8), darling-libplatform (7),
darling-objc4 (4), darling-sqlite (4) and darling-libkqueue (3). Eleven merged without conflicts. Decisions:
- mldr's host-library descriptions: upstream made the same change as x86sim/darling#44 (names as offsets into one
  string per library, `3f9b4c75c`). Upstream's is taken (generated files, its generator, `emu_hl_name()`, the tests),
  so later regenerations merge cleanly.
- darling-xnu: fork() keeps our raw system call (glibc's fork() needs a thread pointer Darling threads do not keep)
  inside upstream's new pipe handshake between parent and child; posix_spawn.c keeps ours (no
  `wait_for_exec_checkin`, as since the first sync of the day); renameat/renameatx_np take upstream's refusal of
  "."/".." before our fsgetpath and document-id bookkeeping; sysctl_kern.c keeps our boot time (realtime minus
  monotonic).
- darlingserver: mach_vm_remap keeps ours (upstream's piecewise remap of shared ranges, not taken in the first sync,
  is not taken now either); the RPC table has our `signal_container` first and upstream's `start_stop_wait` after it.
- darling-libkqueue: write.c keeps our EVFILT_WRITE hang-up handling without the `epoll_event_dump()` call upstream
  dropped.
- src/CMakeLists.txt: our removal of the Classic image tests stays; upstream's `include(PipeWire)` is added.

### Non-root mode after the sync of 2026-12-25

The sync broke Darling's non-root mode (no user or PID namespaces; reported by SUKARDADDY, #924-#926): the system
launchd's jobs inherited `DARLING_NONROOT`, so the per-user launchd that upstream's launchd now starts took itself for
the system launchd. It bootstrapped the system domain again (`darling shell` never returned) and, at its exit, sent
SIGTERM to every "stray" in /proc, which without a PID namespace is every process of the user: a `darling shutdown`
ended the user's whole session. Fixed in launchd (darling): the jobs do not inherit the role, and without a PID namespace
launchd kills no strays. Older than the sync and fixed with it: a guest's `kill(-1)`, `kill(0)` and killpg went to the
host's processes; libsystem_kernel now sends them through darlingserver's `signal_container`, which signals the
container's own processes in non-root mode only. `tests/cli/nonroot-shell.sh` (a step of the AppImage build) checks
`darling shell` and that a bystander survives a guest's `kill -9 -1` and the shutdown. Never run non-root mode on a
machine you care about outside a PID namespace of its own while testing a Darling change (the script refuses to).

### metal2vulkan iDroid series and upstream sync 2026-12-21

x86sim/metal2vulkan's `x86sim` took two merges (pin 247155721 -> e863e8072):
- #9: iDroid's metal2vulkan series (98 patches from tiann/iDroid, applied with `git am`), merged with our fork, with
  two Dozen fixes (dual-source blending, the Vulkan 1.2 floor on Dozen). It came from the retail iPhone work
  (x86sim `t3/retail-iphone`, parked).
- #10: steelbrain's `master` at 67f9d89f3 (113 commits). Upstream had taken several of the same iDroid fixes in its own
  form, so where both sides fixed one thing a single implementation was kept, upstream's when it covers our case.
  #10 lists each choice. Ours stayed for the R32/RG32/RGBA32Float shader blend, the RGB10A8_2P_XR10 alpha through an
  input attachment and the swizzled render targets' null-descriptor fallback. Our broader clean-area tracking for
  shadow reuse gave way to upstream's narrower port.
- `SEMANTICS_VERSION` 2491, `ARTIFACT_FORMAT_VERSION` 639, `RUNTIME_VERSION` 2635 (above both sides).
- Checked by the workspace's fmt, clippy, docs and tests (failures only pre-existing or order-dependent) and an
  iPhone 17 Pro on WSL 2 / Dozen against the previous pin: Home, Settings and Safari render the same, at the same
  Settings-scroll frame rate.

dynarmic's `x86sim` took #15 at the same time (pin 8c809afd0 -> 7943ef156): `A64::Jit::DropLiveTranslations` and
`ResetSharedLockInChild`, used by iDroid's ikernel; additions only, nothing the simulator calls changes. Mesa's
`x86sim` took #5, Dozen's `dualSrcBlend` (above).

### metal2vulkan upstream sync 2026-12-21, second merge

x86sim/metal2vulkan#11 merged steelbrain's `master` at 97e6de68f (38 commits, pin e863e8072 -> 48fdd0aee): the
32-bit float shader blend (upstream's PR 115), vertex stage caches keyed on stepped attributes, attachment reads that
check every attachment of their image, discards of a whole level from the undefined layout, and BGR10_XR_sRGB refused
again with the sRGB transfer gone from every sample site. Points to know:
- Upstream's float shader blend and nearest-sampler offsets are its reviewed versions of patches we carried
  (eepytofu's, iDroid#1587); ours gave way to them. Our per-shape extended-range decode stays, without the sRGB
  transfer. Upstream's discards apply only where the pass's render area covers its reach (our render-area hint).
- On top: PR 115's check of colours a draw reads in place refused our extended-range in-shader blends
  (`FetchedAttachment`); it now leaves a colour not held as its own format as before.
- `SEMANTICS_VERSION` 2492, `ARTIFACT_FORMAT_VERSION` 640, `RUNTIME_VERSION` 2636 (above both sides). The runtime's
  disk cache keys lowerings and render records on the first two, so each phone's first run after the update lowers
  its pipelines again: a record of the old versions is a miss and is removed, and the old lowerings go
  (an iPhone 18 Pro's cache went from 230 lowerings and 163 records to 127 and 88 at its first boot, no error).
- Checked by the workspace's fmt, clippy, docs and suites, the runtime's device tests (RTX 5090, RADV, lavapipe)
  against e863e8072, `mtlvk --floor` / `selftest` / `selftest-compute` on Dozen and lavapipe, and an iPhone 18 Pro on
  WSL 2 / Dozen against main's CI AppImage with only mtlvk swapped (boot time and Settings-scroll frame rate the same,
  #765's cold-cache launch, WebGL).

### Other forks' upstream sync 2026-12-21

The forks outside the Darling and metal2vulkan trees, brought up to their upstreams:
- Fast-forwarded (no commits of ours): `xbyak` `master` (herumi, 14 commits, `4efdccf26bc0`), `fmt` `main` (fmtlib, 12,
  `0dc52999e668`), `Catch2` `devel` (catchorg, 1, `a249cd6dbc9a`), `biscuit` `main` (lioncash, 2, `b4bb89a324f7`),
  `darwin-tools-linux-llvm` `main` (xtool-org, 1, `4ba804b8c77c`) and `iDroid` `main` (tiann, 34, `409148180bd8`).
- Merged (`--no-ff`): `llvm-project` `xtool` took xtool-org's `xtool` at `9d5585fbf052` (444 commits; merge
  `70ade89a4fae`). Our one commit there, `97e187f63532` (lld: support Apple platforms), was Kabir Oberai's first
  version of upstream's `[lld][Darwin] Support Apple platforms`: the merged tree is upstream's.
- dynarmic (x86sim/dynarmic#16, pin `7943ef156` -> `a5fb17ab1`) pins the new xbyak, fmt, Catch2 and biscuit heads.
  Its submodules point at the upstreams, not at these forks (darlinghq/dynarmic's `.gitmodules` names the forks), and
  its pins were far behind them: xbyak v7.33.2 -> v7.48+ (359 commits), fmt 11.1.4 -> 12.2.0+ (742), Catch2 v3.8.0
  -> v3.16.1+ (295), biscuit 71 (RISC-V only, not built). xbyak (libarm64jit's emitter) and fmt (assert and log
  messages) reach the phone; Catch2 is dynarmic's tests only. xbyak's `Cpu` detects the features dynarmic uses as
  before, so `key.rs`' copy of those conditions still matches, and the translation caches keep their key
  (`kCodegenVersion` unchanged): none of xbyak's encoding fixes is a form dynarmic emits.

Checked by dynarmic's A64 tests and unicorn fuzzers with CPU feature detection on and off (the same results as the
old pins, assertion for assertion, with the fuzzers' seed and order fixed), `tests/arm64` (fastmem, frint,
fastdispatch, liveprofile), and an iPhone 18 Pro (iOS 27.2, WSL 2) against main's CI AppImage with only libarm64jit
swapped, both built the same way (Ubuntu 24.04, clang 23): the same boot time to the home screen with empty
translation caches (main 51.5 / 46.9 / 46.9 s, the new pins 46.3 / 46.4 / 47.3 s, alternating), Settings scrolls,
an app installs and launches, #765's cold-Metal-cache launch of opentennis draws with no trap, a WebGL page draws.

Points to know:
- Nothing pins the iDroid, darwin-tools-linux-llvm or llvm-project branches. iDroid's `x86sim` branch (the retail
  iPhone gitlink, x86sim `t3/retail-iphone`, parked) was left as it is. `x86sim dev` installs xtool
  (`tools/dev/pins.toml`), which downloads our `v1.2.0-x86sim.1` toolset release of darwin-tools-linux-llvm, a tag
  on no branch. That tag and `v1.1.0-x86sim.*` pin llvm-project commits (`71b333ea`, `2a0358b3`: arm64_32 chained
  fixups in lld, the overflow-index check) that are on no branch of x86sim/llvm-project and that GitHub no longer
  serves. A new toolset release on upstream's LLVM (its `lld -r`) needs those lld changes written again (the check:
  `tests/dev/watchos-chained-fixups`), then a tag, a release build, xtool's `darwinToolsVersion` and the
  `sdk_stamp` in pins.toml.
- A libarm64jit built on CachyOS doesn't run on a CPU without AVX-512: `-static-libstdc++` links CachyOS's
  `libstdc++.a`, which is built for x86-64-v4 (`launchd_sim killed by signal 4`). Build it for another machine in
  Ubuntu 24.04, as CI does.

### darlingserver and libsystem_kernel go together 2026-12-24

Fewer and cheaper calls to darlingserver (x86sim/darlingserver#16, x86sim/darling-xnu#29 and #30). Points to know:
- Never mix the two halves of a build: the client makes a call an older darlingserver doesn't know (`process_facts_attach`)
  and waits for its answer forever, and the shared message queues have a new layout (`DSQ_VERSION` 4).
- A process's executable path, user and group ID, 64-bit flag and Darling's signing flags are also in a table every process
  reads without a call (`darlingserver/process-facts.h`). Code that changes one of them calls `Process::publishFacts()`.
- A thread skips setting the voucher it has. What takes a send right away counts it (`dtape_sq_name_ended()`).
- A thread's socket is connected to darlingserver at its first send. Later sends carry no address.

### What darlingserver maps, for the translator 2026-12-24

libsystem_kernel calls `__darling_server_mapped` (x86sim/darling-xnu#31), which libarm64jit sets, with every block darlingserver
maps into the process. The guest frees such a block in 16K pages, Darling maps it in 4K pages, and Linux joins two that
touch, so only this says where the free has to end (#885: the next block went with it). A libarm64jit with an older
libsystem_kernel frees too much again. The test: `tests/arm64/oolfree`.

### Translator: guest calls are host calls 2026-12-23

dynarmic's `x86sim` (x86sim/dynarmic#21) translates a guest `bl` / `blr` / `ret` to a host call / return when translations
are shared (libarm64jit, ikernel). Points to know:
- The guest calls in flight are on the running thread's own stack (at most 64 KB) while translated code runs, and are
  forgotten whenever it stops: an exit to the host, a halt, a return to another address. Only host code entered through
  dynarmic's exits may use rsp; spills are in the JitState.
- `UserConfig::flags_undefined_across_calls` (on by default, only used with shared translations): a guest function does
  not read flags its caller or a function it called left. Clang's outlined functions do ("cmp; ret"), so a return counts
  only after the function restored its frame, or after a conditional branch: outlined code has none (no function of iOS
  27.2's dyld cache returns flags from behind one). The fuzzer (`tests/A64/x86sim_diff.cpp --shared`) turns it off.
- `HaltExecution` lowers the call stack limit, so the one compare a call makes sees a halt too.
- Links are one `jmp` / `call` / `jcc rel32`; code that rarely runs goes to pages of its own.
- libarm64jit and ikernel pin SP, x0, x8, x19, x1, x30, x20, x9 and x10 (`X86SIM_A64_PIN` / `IDROID_JIT_PIN`), not NZCV.
- `kCodegenVersion` is 0x54: every phone translates its caches again once.
- dynarmic keeps a signal stack the thread already has (`exception_handler_posix.cpp`). darling-xnu's `sigexc.c` keeps
  its state right below Darling's own, and since the sync of 2026-12-17 `abort()` or `raise()` on the main thread of a
  guest process wrote below dynarmic's instead and died with SIGSEGV before the program's handler ran.

### metal2vulkan fetch order 2026-12-14

x86sim/metal2vulkan's `x86sim-fetch-order` (on `x86sim` after #5's merge and its two follow-ups: the linear
stand-in's DRM-modifier refusal, `retained_shared_ranges` on upstream's `reads_unbound` / `writes_unbound`) orders a
framebuffer fetch within a draw in the runtime itself: local reads (`VK_KHR_dynamic_rendering_local_read`, rule 2's
twentieth form there) read a colour in place through an input attachment inside the dynamic rendering, and a fetching
point, line or triangle list draw of at most 65,536 primitives is drawn one primitive at a time with a by-region
barrier between them (METAL.md, Next and known gaps). mtlvk's own split (#387) is reverted with it: it split on every
form, through the feedback loop's end and begin of the rendering a triangle (#385's 5.4 s command buffers).

### Unmodified forks removed 2026-12-12

The 164 forks that held no change of ours (mirror branches only) were deleted, and every submodule that used one,
in darling and in darling-corefoundation, darling-libxpc, darling-metal, darling-nghttp2, xcbuild and dynarmic, points
at its upstream. No upstream pin moved (those six moved only to their `.gitmodules` commits); each is reachable from its upstream's branches or tags (checked, and a fresh
recursive `git submodule update --init` of darling ran clean). In an existing checkout run
`git submodule sync --recursive` once. Checkouts of older x86Sim commits still name the deleted copies.

Pushing needs SSH: the gh OAuth token lacks the `workflow` scope, so HTTPS pushes of upstream
history containing `.github/workflows` are rejected.
