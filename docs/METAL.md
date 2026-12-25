# Metal stand-in for the iOS simulator (Linux, Vulkan)

Status: the five stages of the original plan work (handshake/device, buffers + textures over shared memory, blit and clear
passes, command buffers with handlers, shared events; compute: metallibs and runtime-compiled source,
function constants, compute pipelines, compute encoders, samplers, threadgroup memory, real GPU addresses;
**render** (stage 5): render pipeline states, vertex descriptors, blending, depth-stencil states, MSAA + resolve,
render encoders with all bindings, fixed-function state and draws, textures over IOSurfaces shared across
processes, imported without copies). mtlprobe: 46/46 when stage 5 landed (the output below); 48 of 49 with today's
probe ([LINUX-BUILD.md](LINUX-BUILD.md): the one failure is the 1206-wide IOSurface render).

**Metal is on by default**, in the launcher (its boot setting passes `X86SIM_METAL=all` to
`x86sim ctl boot`) and in `x86sim ctl boot` run by hand (`all` when `X86SIM_METAL` is unset); `X86SIM_METAL=0`
gives the software renderer. With software rendering iconservicesagent has no Core Image context (CoreUI's
`+[CUIShapeEffectStack sharedCIContext]` is nil without a Metal device and it traps), so icons it has not cached yet,
such as Settings' row icons, stay gray placeholders. CoreAnimation's own Metal renderer composites the screen on the host GPU into
SimFramebuffer's swapchain IOSurfaces, and it draws the iOS 26 glass dock platter that the software renderer leaves
out. MercuryPosterExtension draws the default wallpaper, which matches a Mac's since the `uint4` alignment fix. Apps get
a device too: Settings, Calendar, Safari and Maps' Metal map view work. Presents wait for real GPU completion.
If mtlvk does not start, the boot uses software rendering; if it dies, the boot starts it again. See "CoreAnimation on
Metal" and "Robustness" below.

Cross-process IOSurfaces (`com.apple.IOSurface.Remote`, host/iosurfaced/iosurfaced) are **on by default**.

## Architecture as built

```
 sim app (mtlprobe)                     metalhostd (Darling, sim binary)                mtlvk (native Linux)
 Metal.framework -> MTLSimDriver  --XPC-->  Apple's MTLSimImplementation      --VKMTL-->  metal2vulkan-runtime
  "com.apple.metal.simulator.<proc>"         + MetalSerializer deserializer    Unix sock   (Metal API on Vulkan)
  MTLBuffer = mmap MAP_SHARED|ANON           replays on VKMTLDevice (vkmtl.m)   + memfds    -> NVIDIA RTX 5090
  -> xpc_shmem (darlingserver memfd)  ====  same pages  ====  syscall 599 -> fd  ==SCM_RIGHTS==> mmap + VK_EXT_external_memory_host
```

- **metalhostd** (`metalhostd.m` + `vkmtl.m`, one iossimulator binary; arm64 build in `host/metalhostd/arm64`): dlopens the runtime's
  `MTLSimImplementation`, rebinds its (and MetalSerializer's) GOT entries for `MTLCreateSystemDefaultDevice` /
  `MTLCopyAllDevices` to ours, and calls `init_with_xpc_connection(listener, registryID, 0)` for every service name in
  `X86SIM_METAL_NAMES` (a launchd job with those `MachServices`). Everything Apple's server does (handshake, buffers
  from xpc_shmem, object commands, command-buffer segments, getBytes into the app's shmem, completion messages 100/101,
  event listeners) is Apple's code; only the `id<MTLDevice>` below it is ours.
- **vkmtl.m**: `VKMTLDevice`, `VKMTLBuffer`, `VKMTLTexture`, `VKMTLCommandQueue`, `VKMTLCommandBuffer`,
  `VKMTLBlitCommandEncoder`, `VKMTLRenderCommandEncoder`, `VKMTLRenderPipelineState`, `VKMTLDepthStencilState`,
  `VKMTLSharedEvent` (also MTLEvent), `VKMTLFence`, `VKMTLHeap`, `VKMTLArgumentEncoder`, and for compute `VKMTLLibrary`,
  `VKMTLFunction`, `VKMTLComputePipelineState`, `VKMTLSamplerState`, `VKMTLComputeCommandEncoder`. Commands are recorded per command buffer and sent on commit; completions come back asynchronously and
  run the handlers. Unimplemented selectors are logged (`vkmtl: unimplemented -[...]`) and answer 0/nil
  (`forwardInvocation:` with signatures from the Metal protocols).
- **mtlvk** (`linux/mtlvk/`, Rust): one thread per metalhostd connection; object table (buffers, textures, queues,
  events); executes commands with steelbrain/metal2vulkan's runtime crate (`external/metal2vulkan`, our fork's `x86sim`
  branch; license GPL-2.0-or-later OR LGPL-3.0-or-later; mtlvk takes the same). Buffers are imported **without copies**:
  our mmap of the memfd is one `import_host_memory` block (VK_EXT_external_memory_host) and the buffer is placed in it;
  if a driver refuses (amdgpu always does: libdrm asks `AMDGPU_GEM_USERPTR_ANONONLY` and the pages are shmem, issue
  #39), mtlvk makes a dma-buf of the same memfd range through `/dev/udmabuf` and imports that
  (`VK_EXT_external_memory_dma_buf`; darlingserver seals its memfds `F_SEAL_SHRINK`, which udmabuf requires). Only where
  that is refused too (no or no access to `/dev/udmabuf`, a range past its `size_limit_mb`, `MTLVK_UDMABUF=0`) mtlvk
  mirrors the buffer around each command buffer, and if Darling only has a snapshot fd, metalhostd copies
  (`BUF_WRITE`/`BUF_READ`). Only the mirrors a command buffer reaches are copied (to the GPU before it, back after
  it): the buffers its commands name, those behind the textures they name, and what its shaders reach without a
  command naming it, which metalhostd reports at commit as one `C_TOUCH` (`host/metalhostd/vkmtl_reach.h`: the
  resources an argument encoder wrote into an argument buffer that is bound or `useResource:`d, transitively, and
  every resource of a heap the command buffer `useHeap:`d); a mirror's GPU address in `setBytes` data counts too.
  A metalhostd older than protocol version 2 reports none of this, and mtlvk then copies every mirror around every
  command buffer. `MTLVK_MIRROR_ALL=1` does that for every client (for an app that reaches buffers some other way,
  e.g. addresses it wrote into a buffer itself without `useResource:`); `MTLVK_NO_IMPORT=1` mirrors every buffer
  (the path of a device that imports nothing, such as Dozen, on any GPU: `mtlvk selftest-compute` tests it this
  way). After a mirror's first copy, only the words the guest's CPU changed since go to the GPU, and only those the
  GPU changed come back: a command buffer committed while an earlier one's writes are still in the GPU's copy leaves
  them there (#733: Core Image writes a 4:2:0 surface's planes in two command buffers). Textures live in mtlvk;
  replaceRegion/getBytes of Private textures go through a staging blit.
- **Protocol**: `host/metalhostd/vkmtl_proto.h` (mirrored by `linux/mtlvk/src/proto.rs`): 16-byte header, requests with
  seq get replies, `CB_COMMIT` carries a list of commands (copies, fill, mipmaps, render pass, signal/wait, compute
  encoder BEGIN/state/dispatch/END), `EV_CB_DONE` comes back. Stage 4 added `LIB_NEW`, `FUNC_NEW`, `CPS_NEW`,
  `SAMPLER_NEW`; `BUF_NEW`'s reply carries the buffer's GPU address. HELLO carries the client's `VKMTL_VERSION`
  and its reply ends with mtlvk's feature bits (`VKMTL_FEATURE_*`): an older client ignores them, and a client sends
  a newer command (`C_TOUCH`) only to an mtlvk that offered it.
- **Darling** (our forks' `x86sim` branches, [REPOS.md](REPOS.md); all marked `x86Sim:`):
  - darlingserver RPC `x86sim_memfd_for_region` (appended last in generate-rpc-wrappers.py so older clients keep their
    call numbers) + libsystem_kernel BSD syscall **599**: `fd = syscall(599, addr, len, &offset, &shared)` returns the
    memfd behind a range of the caller's memory (made shared first, as `mach_make_memory_entry` does).
  - darlingserver: anonymous `MAP_SHARED` memory (Linux "/dev/zero (deleted)") is moved into a memfd when it is
    shared, like private memory, instead of being handed out as a snapshot. MTLSimDriver allocates every MTLBuffer
    (and getBytes destination) with `mmap(MAP_SHARED|MAP_ANON)`; with snapshots the GPU's results never reached the app.
- **simshim**: `xpc_connection_enable_sim2host_4sim` is skipped for `com.apple.metal.simulator*`,
  `com.apple.IOSurface.Remote`, `com.apple.FileProvider.sim2host`, `com.apple.CoreSimulator.NearbyInteraction`,
  `com.apple.modelmanager.simulator` and connections with no name yet (it packs messages in the host's macOS XPC format
  for the Mac-side service; our services are inside the simulator and its libxpc dropped them).
- **IOSurfaces** (stage 5): `iosurfaced` (host/iosurfaced) serves `com.apple.IOSurface.Remote`: surfaces are
  `mmap(MAP_SHARED|MAP_ANON)` memory that every process maps from the `MemoryObject` xpc_shmem (darlingserver moves
  it into a memfd). For a texture over a surface (message 13: MTLSimImplementation calls
  `IOSurfaceLookupFromXPCObject` and then `newTextureWithDescriptor:iosurface:plane:`), metalhostd's IOSurface
  client maps the same pages. vkmtl wraps them in a VKMTLBuffer (memfd through syscall 599, imported by mtlvk
  without a copy), and mtlvk makes the texture with the runtime's `Buffer::new_texture` (over a host import the
  runtime copies it into an image of its own and back; large render targets are mtlvk's VRAM proxies instead).

## Gating

`x86sim ctl mksimdevice` (core mksimdevice.rs) adds the `com.x86sim.metalhostd` job only when `X86SIM_METAL` is set and not `0`.
`x86sim ctl boot` (core `boot/mtlvk.rs`) starts this boot's mtlvk on `mtlvk<key>.sock` in its socket dir (log
`mtlvk<key>.log` beside it; the socket dir is `x86sim-st-<hash of the state dir>` in the run dir, short whatever the
root, #455; the key names the GPU choice, see [GPU selection](#gpu-selection)), or shares a
running one (`A64_MTLVK_SOCKET`), and waits for the socket while mtlvk runs, up to 30 s (Dozen's first start on WSL 2
can take seconds to enumerate the adapters). If mtlvk does not come up, it boots with `X86SIM_METAL=0`:
- `X86SIM_METAL=1`: `com.apple.metal.simulator.mtlprobe` only (the test client).
- `X86SIM_METAL=proc1,proc2`: `com.apple.metal.simulator.<proc>` for those processes (MTLSimDriver looks up
  `com.apple.metal.simulator.<getprogname()>` first).
- `X86SIM_METAL=backboardd`: CoreAnimation's render server (backboardd) composites with Metal. Every other process
  keeps the software path, except iconservicesagent: mksimdevice adds it to every process list, as it cannot render
  icons without a device.
- `X86SIM_METAL=all`: also the generic `com.apple.metal.simulator`, so every process gets a device (SpringBoard,
  the wallpaper poster, RenderBox, apps). **This is the launcher's default.**
- `X86SIM_METAL=backboardd,PosterBoard,MercuryPosterExtension`: CA plus the wallpaper only (apps stay software).
- `X86SIM_IOSURFACE` (default 1): the iosurfaced job, and no `IOSURFACE_REMOTE_EMULATED`. `X86SIM_IOSURFACE=0`
  goes back to per-process emulation (IOSurfaces cannot be shared; Metal IOSurface textures then fail).
  `X86SIM_IOSURFACE_LOG=1`: iosurfaced trace.

Diagnostics (mtlvk): `MTLVK_DUMP_PASSES=<dir>` (colour attachments after every render pass, resolve textures for
MSAA; every level of the textures a compute encoder bound; compute buffer bindings logged; `MTLVK_DUMP_MAX`
command buffers, default 60; view with a raw-to-PNG script), `MTLVK_DUMP_REPLACE=<dir>` (every replaceRegion's
bytes), and refused render pipelines are written to `var/metal/failed/` (replay through the compiler: `rpsrepro
<profile> <id>-vert.metallib <id>-frag.metallib I:FORMAT... stencil=N`; through metal2vulkan-runtime on this GPU, as
RPS_NEW does: `rpsgpu <id>-vert.metallib <id>-frag.metallib I:FORMAT... depth=N stencil=N samples=N` — the dump
holds no vertex descriptor, so a function with `[[stage_in]]` stops at `VertexAttribute`). `astctest` (bin) + tools/debug/astccmp.py check MTLSimDriver's ASTC kernel
against a CPU decoder.
What a pipeline costs the GPU: `MTLVK_DRAW_STATS=1` counts draws by pipeline name ("vertex/fragment"), and
`MTLVK_SKIP_PSO=a,b` skips the draws of pipelines whose name holds one of them, to measure a frame without it.
`SIGUSR1` makes mtlvk print its statistics and the runtime's metrics to its log.
More mtlvk diagnostics (all in mtlvk's environment, i.e. the launcher's; off when unset):
- With `MTLVK_DUMP_PASSES`: `MTLVK_DUMP_IDS=<hex id,...>` only passes rendering into one of these textures,
  `MTLVK_DUMP_RESOLVES` only passes with a resolve texture (either one leaves compute encoders out),
  `MTLVK_DUMP_AFTER=<s>` nothing until that many seconds after the first pass that would be dumped,
  `MTLVK_DUMP_SAMPLED_BY=<fragment function>` also the textures the draws of that fragment function sample.
- `MTLVK_FAILED_DIR=<dir>`: where refused pipelines go (default `var/metal/failed`, relative to mtlvk's working
  directory).
- `MTLVK_LOG_PASSES`: every pass, binding and draw on mtlvk's stderr.
- `MTLVK_TIMING`: per command buffer its encode, commit-to-complete and GPU time, summarised every 300 command
  buffers; `MTLVK_TIMING=2` adds a line per command buffer (its stages on the GPU clock, its mirror copies).
- `MTLVK_SKIP_RESOLVE_DRAWS`: skips every draw of passes with a resolve texture; `MTLVK_SKIP_FRAG=a,b` skips, in those
  passes, the draws whose fragment function is named (exactly) in the list.
- `MTLVK_MIRROR_CHANGED=0`: a mirror is copied whole to the GPU before a command buffer and back after it, not only the
  words the CPU or the GPU changed.
- `MTLVK_MIRROR_THREADS=<n>` (default 4): a mirror of 2 MB or more is looked through on this many threads for what the
  CPU changed, before a command buffer. The copy back is made on the completion thread alone.
- `MTLVK_OCCLUSION_HACK` (test, visionOS): pipelines whose fragment function is none, `fsOcclusion` or
  `fragmentShaderClearAll` write no colour (RealityKit's fsOcclusion writes only a sample mask; Vulkan leaves the
  attachment undefined, NVIDIA showed black).
- `MTLVK_PROF_TRIGGER=<file>`: with `MTLVK_MEMSTATS=<s>` and jemalloc preloaded, the file's appearance makes mtlvk
  remove it and write a jemalloc heap profile (`prof.dump`).
- Memory: `MTLVK_MMAP_THRESHOLD=<KiB>` (default 256; `0`: glibc's dynamic threshold) and `MTLVK_ARENA_MAX` (default 4;
  `0`: glibc's 8 per core) for mtlvk's malloc; `MTLVK_FILETRIM=<MB>` (default 8) drops clean file pages once mtlvk's
  file-backed memory grew that much since the last trim.
- `MTLVK_GPU_KEEPALIVE_MS=<ms>`: while a client is connected, a 4-byte fill is committed this often so the GPU never
  powers down between frames (`linux/mtlvk/src/keepalive.rs`). Default 10 on Dozen, off on every other driver; 0 turns
  it off. Under WSL 2 the GPU starts powering down ~50 ms after its queue goes idle and the transition takes ~0.5 s:
  the first frames of every gesture waited 150-500 ms for it (p95 commit to GPU start 120-155 ms; with the
  keepalive 1.4 ms).
- `MTLVK_IDLE_EXIT=<s>`: mtlvk ends after this long with no client and no running phone naming its socket
  (default 30; `0`: never).

Optional: `X86SIM_VKMTL_LOG=1` (metalhostd trace), `X86SIM_VKMTL_DUMP=1` (metalhostd saves every metallib it
receives as `lib-<pid>-<n>.metallib` in its `$HOME/tmp`, the device's `data/tmp`), `X86SIM_METAL_PROFILE=<n>`
(hostFeatureProfile, default 10001 =
Mac2 + Common3, no tile shaders), `MTLVK_LOG=1` (mtlvk trace). The `MTLVK_*` variables reach mtlvk from the
environment of the boot that starts it (`MTLVK_LOG=1 x86sim aot --device PHONE sim start`), not from x86sim.env; an mtlvk already
running for other phones on that GPU keeps the environment it started with.
In the guest (libsimshim): every render or compute pipeline `MTLSimDevice` refuses is logged with its functions and the
compiler's message (the first 30 per process, on the app's stderr: `x86sim launch --console`, `x86sim logs`;
`X86SIM_METAL_ERRLOG=0` off); `X86SIM_METAL_RETARGET=0|log` and `X86SIM_METAL_FBFETCH=0` switch the device-build
workarounds (WORKAROUNDS.md); `X86SIM_METAL_LIMITS=gpu` and `X86SIM_METAL_MAX_BUFFER_MB`, `_WORKING_SET_MB`,
`_MAX_THREADS`, `_THREADS_XYZ`, `_TG_MEMORY_KB` (all unset by default) give apps other device limits than MTLSimDriver's
fixed ones (see "Device limits" below). These are read at boot (the environment or x86sim.env) and reach every process
of the phone through sim.env, MTLCompilerService included.
Metal's shader cache hides a change of `X86SIM_METAL_RETARGET`: a function MTLCompilerService compiled once (with the
retarget) is read from the cache (`com.apple.metal` in the process's `Library/Caches`, under the device's `data/`), so
with `=0` the same metallib still works and only shaders not compiled before are refused. To see what `=0` does,
remove those `com.apple.metal` folders with the phone stopped, or erase the app or the phone.
Slow or hung GPU work (issue #37: amdgpu `ring gfx_0.0.0 timeout`, thread `m2v-submit`): mtlvk.log names the Vulkan
driver and version at start, logs every command buffer still not complete `MTLVK_HANG_SECS` s after its commit
(default 1, `0` = off) with what it carries (passes and target sizes, draws, dispatches, blits, its pipelines'
function names, event waits with whether each is met: a wait not met is held on the host and never reaches the GPU)
and how long it finally took, and logs the device's first loss with the driver's fault report (`VK_EXT_device_fault`,
where the driver gives one), also with `MTLVK_HANG_SECS=0`. The device is not recreated: the phones on that mtlvk keep
their last frame until restarted. On RADV, `RADV_DEBUG=hang` in mtlvk's environment (the launcher's) also writes a hang
report (`~/radv_dumps_*`); it slows every submission.
The connect, close and hang lines carry the wall-clock time and the client (connection number, pid, program and the
phone's systemd scope, `x86sim-<pid>.scope`); a close says how many of its command buffers were still in flight.
Every phone's completions run on the runtime's one completion thread (`m2v-complete`), so mtlvk never waits on a
client there: what a client does not read is queued for that connection's writer thread (`conn<n>-out`), and a
client that leaves 256 MB unread is cut off (issue #295: a dying phone that stopped reading held every other phone's
completions until its processes were gone).

## GPU selection

Each device has a GPU setting, applied at its next start: `auto` (mtlvk's own pick among the Vulkan devices above
metal2vulkan-runtime's floor: a discrete GPU, else an integrated one, else the first, a CPU device last; the floor
reads only what a device reports, so a device whose creation fails (`vkCreateDevice`) gives way to the next one in that
order (issue #362: Dozen listed an RX 6750 XT above the floor that it could not create, and the phone drew in software
without Metal); where the loader finds no usable device, or none of them could be created, and the host has no lavapipe
of its own, mtlvk runs again with the one that comes with x86Sim and takes it, as Apple's simulator always gives apps a
Metal device. A GPU named in the setting is never swapped for another: when it cannot be created, mtlvk fails and the
boot's log says so), `cpu` (a software Vulkan device,
lavapipe: no GPU at all, slow) or one GPU. Set it with `x86sim gpu [PHONE] set
auto|cpu|NAME|ID`, MCP `sim_gpu`, or the device page's GPU section in the hub; `x86sim gpu [PHONE] list` shows the host's GPUs
and the one a running device renders on.

- **Naming a GPU** (`linux/mtlvk/src/gpus.rs`): `mtlvk --list-gpus` prints every Vulkan device as JSON (index, name,
  type discrete / integrated / virtual / cpu, driver, whether it is usable, each item of metal2vulkan-runtime's floor
  it lacks, and its id); `mtlvk --floor` (and `x86sim gpu floor`) prints the same devices in words, one missing item a
  line. A Vulkan 1.2 device is named by its version and everything else it lacks (the runtime reads its Vulkan 1.3
  features through the extensions 1.3 promoted), which is how far a driver such as Mesa's Dozen on WSL 2 is from the
  floor (issue #362). The id is
  `<deviceUUID>,<vendor>:<device>`: the Vulkan deviceUUID stays the same across processes, reboots and driver
  versions, and the PCI vendor:device takes over when it changed (RADV derives its UUID from the PCI address, so a
  card moved to another slot gets a new one). The loader's index is never stored: its order can change between boots.
- **Passing it on**: the setting is kept per device (`BootSettings::gpu`, `core/src/gpu.rs`), and every boot of the
  device reads it, `x86sim ctl boot` run by hand too (`boot::mtlvk::device_id`), and passes it to mtlvk as
  `MTLVK_DEVICE_ID`. `MTLVK_DEVICE_ID=<id>|cpu|auto` in the boot's environment wins over the setting; in `x86sim.env` it is a
  host-wide default for devices left on auto. `MTLVK_DEVICE=<n>` (the n-th device in the loader's order) applies when
  none of them names a GPU. A choice that is not
  there (`cpu` on a host without lavapipe, a GPU taken out) falls back to mtlvk's own pick; the boot's log names the
  device used and warns when `cpu` got a GPU.
- **One mtlvk per GPU choice**: the boot derives a key from the choice (`boot::mtlvk::key`: none for auto, `-cpu`,
  `-i<n>` for an index, else `-` and the first 8 hex digits of the UUID) and runs that choice's mtlvk at
  `<socket dir>/mtlvk<key>.{sock,pid,log}`. Devices that want the same GPU share one mtlvk (it keeps an object table per
  connection); a device switched to another GPU gets another mtlvk and never reuses or stops the one other devices
  still render through. mtlvk writes the device it chose next to its socket (`mtlvk<key>.gpu`), which is how a
  start finds a helper on the same GPU and how a running device's GPU is shown (`phones_list`'s `gpu_name`, the
  hub's device list and overview).
- **Lifetime**: an mtlvk's users are the other devices whose darlingservers or booting `x86sim-boot` processes name
  its resolved socket path in their environment, and the boot of the state dir it belongs to (a device starts its
  helper before its container, so no darlingserver names the socket yet); each device counts once, by its prefix. It
  is stopped only when none is left, by whichever device's stop comes last: a device's stop (`x86sim stop`, `x86sim
  ctl boot --stop`, the hub, MCP, the pool) ends the helpers of its own state dir and the one it shared, which belongs
  to the device that started it (`boot::mtlvk::stop_all`; the boot records a shared helper's socket as
  `mtlvk.shared` in its socket dir). Before, a shared helper whose starting device stopped first outlived the last
  device on it. `x86sim stop` and the other launcher stops then end every unused helper of every device, whatever its
  age, and mtlvk's own `MTLVK_IDLE_EXIT` is the last resort. Helpers are ended by pid and start time. Stopping a
  device starts no mtlvk.
- **lavapipe for `cpu`**: x86Sim comes with its own lavapipe, so `cpu` is a choice on every computer: one with no GPU,
  one with no Vulkan driver or loader installed, or one whose user wants a device off the GPU. `build/lavapipe.sh`
  builds it from Mesa's pinned source release (26.2.8, sha256 checked) with only llvmpipe and lavapipe, no window
  system, and LLVM 23 from apt.llvm.org linked in statically: `libvulkan_lvp.so` (about 77 MB, 18 MB compressed)
  needs only libc, libm, zlib, zstd, libudev and libdrm, and a copy of `libdrm.so.2` and of the Vulkan loader
  (`libvulkan.so.1`) sit beside it. One source change: lavapipe offers `VK_KHR_swapchain` only when a window system
  is built in, and the runtime's floor asks for the extension, so the script turns it on for Mesa's headless
  surfaces. The result is in `linux/mtlvk/target/lavapipe` (`make lavapipe` in a checkout, which needs an LLVM
  with static libraries; an AppImage's payload has it at the same path), where mtlvk looks beside its own binary.
  Which lavapipe `cpu` uses (`gpus.rs` `lavapipe_icd`): `MTLVK_LAVAPIPE_ICD=<lvp_icd.json>`, else
  `~/.local/share/x86sim/lavapipe/lvp_icd.json` (a user's own), else ours, added to the loader's search with
  `VK_ADD_DRIVER_FILES`, else the distribution's, which the loader finds itself. It is added only for `--list-gpus`
  and for `cpu`: `auto` and a named GPU do not load it, except that when the distribution has a lavapipe too, ours
  takes its place for every choice (`prefer_own_lavapipe`): its manifest is `x86sim_lvp_icd.json`, so
  `VK_LOADER_DRIVERS_DISABLE=lvp_icd*` leaves the distribution's out and the CPU is listed once (loaders before 1.3.234
  ignore that and list it twice). The distribution's may be built with LLVM 20 (Ubuntu 24.04's is), which compiles
  some half-float shaders wrong: SwiftUI's path fills drew nothing in one winding direction (x86sim#905,
  llvm/llvm-project#152913, fixed in LLVM 21.1). Ours is built with a newer LLVM, `build/lavapipe.sh` refuses LLVM 20
  and older, and `build/lavapipe-check.c` runs that shader on every build before it is kept. On a
  computer without a Vulkan loader, mtlvk first loads the copy beside our lavapipe, so the runtime's own
  `dlopen("libvulkan.so.1")` finds it loaded. Checked in a container with no Vulkan and no DRM libraries
  (`mtlvk --list-gpus` lists llvmpipe as usable) and with an iPhone 17 Pro booted on it to its home screen and
  Settings.
- **vrooom, a second CPU driver**: `x86sim gpu [PHONE] set vrooom` renders on
  [Google's vrooom](https://github.com/google/vrooom) (Rust, shaders compiled by Cranelift) instead of lavapipe. It is
  newer and less tested, so neither `auto` nor `cpu` ever takes it; the setting stores its id like a GPU's.
  `build/vrooom.sh` (`make vrooom`; an AppImage's payload has it) builds a pinned commit of
  [our fork](https://github.com/x86sim/vrooom), which holds what iOS's shaders need to run fast, without its window
  systems: one 16 MB library that needs libc, libm and libgcc_s, and no LLVM to build, in
  `linux/mtlvk/target/vrooom`. mtlvk gives it at most 8 threads (`VROOOM_THREADS` in the environment wins): on a
  Core Ultra 7 155U 13 threads cost a core more and drew no more frames. There, scrolling Settings for 8 s drew 120-124
  frames on it and 94-102 on lavapipe, for about 280 and 257 ms of CPU time a frame.

## How buffers reach the GPU

A Metal buffer is guest memory behind a memfd (darlingserver), which mtlvk maps. It then takes the first of three
paths that the driver accepts:

1. **By address** (`VK_EXT_external_memory_host`): the mapping is one `import_host_memory` block. No copy. NVIDIA's
   driver takes this.
2. **As a udmabuf** (`linux/mtlvk/src/udmabuf.rs`): amdgpu refuses path 1 (a host-pointer import is a userptr BO,
   libdrm always asks `AMDGPU_GEM_USERPTR_ANONONLY`, and the kernel refuses that for file-backed pages; issue #39).
   mtlvk then makes a dma-buf of the same memfd range through `/dev/udmabuf` (`UDMABUF_CREATE`) and imports that with
   `VK_EXT_external_memory_dma_buf`. No copy either. The kernel takes only a memfd sealed `F_SEAL_SHRINK`, which
   darlingserver sets on its guest memfds. It needs read-write access to `/dev/udmabuf` (the `udmabuf` module; the
   Setup page checks it on AMD) and a range within udmabuf's `size_limit_mb`. `MTLVK_UDMABUF=0` turns it off,
   `MTLVK_UDMABUF=<path>` names another device node. On RADV a texture over an imported IOSurface is used in place
   instead of being copied into an image of the runtime's own (our metal2vulkan fork).
3. **Mirrored**: where both are refused, mtlvk keeps a buffer of its own and copies the guest's bytes in and out
   around each command buffer. This works everywhere and is slow (mtlvk then spends most of its time in `memmove`).

Which path buffers took is in `<socket>.state` (`linux/mtlvk/src/bufstate.rs`), a small JSON file next to the socket,
rewritten at most once a second:

```
{"gpu": "<name>", "udmabuf": "unused" | "on" | "off: <why>" | "unavailable: <why>",
 "direct": <buffers imported by address>, "udmabuf_buffers": <imported as udmabuf>, "mirrored": <copied>,
 "mirror_reason": "<the first reason a buffer was mirrored>" | null}
```

The hub's device overview reads it to say whether a device's GPU buffers are shared or copied.
In mtlvk's log a refusal reason is written in full the first time only; later ones are counted.

## Build and run

```sh
# Linux side (needs Vulkan)
make mtlvk                                                # cd linux/mtlvk && cargo build --release
linux/mtlvk/target/release/mtlvk selftest                 # memfd import, clear, blits, events on this GPU
linux/mtlvk/target/release/mtlvk selftest-compute         # stage 4 handlers: the probe library's kernels
linux/mtlvk/target/release/mtlvk --list-gpus              # the Vulkan devices and their ids
linux/mtlvk/target/release/mtlvk --floor                  # each device below the runtime's floor, with what it lacks
# translator survey: which functions of metallibs compile (function constants get zero values)
linux/mtlvk/target/release/survey <profile.json> <lib.metallib>...
# shaders, on Linux: Apple's Metal toolchain under Darling (x86sim dev setup metal, build/linux-metal.sh),
# target air64-apple-ios26.5-simulator: tests/metal/shaders/build.sh writes probe_metallib.h / probe_source.h,
# which mtlprobe embeds
# Darling side + probe (arm64 builds, on Linux with sdks/)
build/mac-build-arm64-shims.sh metalhostd iosurfaced mtlprobe         # -> host/*/arm64/..., tests/metal/arm64/mtlprobe
# Darling changes (no sudo needed: only darlingserver and libsystem_kernel change; replace by rename, they may be busy)
cd external/darling/build && ninja src/external/darlingserver/darlingserver src/external/xnu/darling/src/libsystem_kernel/libsystem_kernel.dylib
# test: starts mtlvk, boots a minimal arm64 device (metalhostd + mtlprobe + iosurfaced) in its own prefix
SECS=60 tests/metal/run-probe-a64.sh
# the normal boot: Metal for every process (the boot starts mtlvk; X86SIM_METAL=0 for software rendering)
X86SIM_METAL=all A64_KEEP=1 tools/launcher/target/release/x86sim ctl boot
```

Probe output (2026-10-27, RTX 5090, driver 615.78.08), stage 5 (46/46). Every result is checked on the CPU:

```
...stage 1-4 checks as below...
PASS render pipeline tri_vs/color_fs (BGRA8)
PASS clear + coloured triangle: 0 of 4096 texels wrong (1953 inside), (8,56) BGRA=30,34,191,255 (18.3 ms)
PASS render pipeline quad_vs/tex_fs (vertex descriptor, RGBA8)
PASS indexed quad (uint16), vertex descriptor, texture + sampler, tint: 0 of 4096 wrong, (40,20)=176,36,210,255
PASS blending 50% red over blue (src alpha, 1 - src alpha): 0 wrong, BGRA=128,0,127,191
PASS scissor rect (32,8 16x24): 0 wrong
PASS depth-stencil state and pipeline with a Depth32Float attachment
PASS depth test (Less, write): 0 of 4096 wrong, (8,8) BGRA=255,0,0 (40,8)=0,0,255
PASS 4x MSAA triangle resolved: 0 wrong off the edge, edge (20,20) BGRA=86,168,0,255
PASS texture over IOSurface 1 (64x64 BGRA, bytesPerRow 256)
PASS render into the IOSurface, read through IOSurfaceGetBaseAddress: 0 wrong
INFO child process 53: IOSurface 1 64x64: 0 wrong, 1953 inside
PASS process 53 looked IOSurface 1 up and read the rendered pixels (exit 0, spawn 0)
SUMMARY 46 passed 0 failed
```

The triangle check compares every texel off the diagonal with the CPU's barycentric interpolation (+-2/255). The
quad checks every texel against the 8x8 source texture (nearest), with the green channel halved by the tint from
`setFragmentBytes`. The IOSurface test renders into a texture over a surface made by `IOSurfaceCreate`. The
pixels are read through `IOSurfaceGetBaseAddress`, then by a child process (`posix_spawn` of mtlprobe
`readsurface <id>`, which calls `IOSurfaceLookup`).

Stage 4 (34/34):

```
...stage 1-3 checks as below...
PASS newLibraryWithData (probe.metallib, 29331 bytes, iOS-simulator AIR): reduce_sum,fconst,sample_tex,fill_tex,saxpy_bytes,via_ptr,vadd (2 ms)
INFO pipeline vadd: threadExecutionWidth=32 maxTotalThreadsPerThreadgroup=512 staticThreadgroupMemoryLength=0 (2 ms)
PASS compute pipeline vadd (width 32, max 512)
PASS vadd float x4096: 0 wrong, c[3]=998.5 (status 4, 1.3 ms)
PASS setBytes params + dispatchThreadgroups (saxpy): 0 wrong
PASS kernel writes a 100x60 RGBA8 texture (getBytes): 0 texels wrong, (7,5) = 7,5,12,255
PASS threadgroup-memory reduction (16 groups x 256): 0 of 16 sums wrong, sum[0]=228736
PASS function constants (float 2.5, bool true by index; int 3 by name): 0 wrong, y[2]=-5.5
PASS setSamplerState + texture sample in a kernel: 0 of 6000 wrong
PASS kernel reads buffer pointers (gpuAddress 0x100020000, 0x100028000) from memory: 0 wrong
PASS newLibraryWithSource (probe.metal): reduce_sum,fconst,sample_tex,fill_tex,saxpy_bytes,via_ptr,vadd (0 ms)
PASS vadd from newLibraryWithSource: 0 wrong
SUMMARY 34 passed 0 failed
```

Stages 1-3 (unchanged):

```
PASS MTLCreateSystemDefaultDevice() = 0x7f8503708880 (523 ms)
INFO name="Apple iOS simulator GPU" class=MTLSimDevice registryID=0xf02326ddc9527b2d
INFO maxBufferLength=268435456 unified=0 lowPower=0 headless=0 recommendedMaxWorkingSet=0
INFO maxThreadsPerThreadgroup=512x512x64 argumentBuffersSupport=0
INFO families: Apple4=0 Apple7=0 Apple9=0 Mac2=0 Common1=1 Common2=0 Common3=0 Metal3=0
PASS texture replaceRegion/getBytes round trip (64x64)
PASS command buffer completed: status 4 error none (16.0 ms)
PASS GPU clear to (1, 0.5, 0.25, 1) read back via blit: first texel BGRA = 64,128,255,255, 0 of 12288 texels wrong
PASS blit buffer->buffer (4096 bytes)
PASS blit buffer->texture (8x8 at 40,40), read with getBytes
PASS shared event signaled by GPU: 42
PASS CPU setSignaledValue(50) released it; it signaled 60 (value 60)
PASS notifyListener:atValue:70 fired (70)
PASS 100 command buffers in order (96.6 ms total)
SUMMARY 23 passed 0 failed
```

The device name, families and limits the app sees are the client's own (MTLSimDriver's `MTLSimDevice` hard-codes
`featureProfile` 1 -> Common1, maxBufferLength 256 MB, "Apple iOS simulator GPU"), as on a Mac; the server's
`registryID` (the Vulkan device's) and `hostFeatureProfile` come from us.

### Device limits (`X86SIM_METAL_LIMITS`, `X86SIM_METAL_MAX_BUFFER_MB`, ...)

MTLSimDriver's limits are its own, whatever the host can do, on a Mac as here. Each has a switch of its own, unset by
default (MTLSimDriver's value, as Apple's simulator); `X86SIM_METAL_LIMITS=gpu` sets them all to what mtlvk and
metal2vulkan back, and a switch of its own still wins over it:

| Limit | MTLSimDriver | Where it comes from | Switch (its maximum) | `X86SIM_METAL_LIMITS=gpu` |
|---|---|---|---|---|
| `maxBufferLength` | 256 MB | `mov w0, #0x10000000` | `X86SIM_METAL_MAX_BUFFER_MB` (2048: metal2vulkan-runtime's `MAX_BUFFER_LENGTH`, which mtlvk's HELLO also reports) | 2048 MB |
| `recommendedMaxWorkingSetSize` | 0 | not forwarded to the client (vkmtl gets mtlvk's 4 GiB in the HELLO) | `X86SIM_METAL_WORKING_SET_MB` (the phone's memory, `hw.memsize`: the host's; the value is advice to the app) | 4096 MB, mtlvk's HELLO value |
| `maxTotalComputeThreadsPerThreadgroup` (every compute pipeline's `maxTotalThreadsPerThreadgroup` is at most this) | 512 | `_MTLDevice`'s limits table for `featureProfile` 1 | `X86SIM_METAL_MAX_THREADS` (1024, a pipeline's maximum in metal2vulkan) | 1024 |
| `maxThreadsPerThreadgroup` | 512 x 512 x 64 | the smaller of its own 512 x 512 x 512 and the host's (vkmtl: 1024 x 1024 x 64) | `X86SIM_METAL_THREADS_XYZ` as `WxHxD` (1024x1024x64, Vulkan's `maxComputeWorkGroupSize` on the lab's GPUs) | 1024 x 1024 x 64 |
| `maxThreadgroupMemoryLength`, `maxComputeThreadgroupMemory` | 16 KB | the smaller of its own and the host's (vkmtl: 32 KB) | `X86SIM_METAL_TG_MEMORY_KB` (32) | 32 KB |

- A value that is not a whole number from 1 to the switch's maximum (or `WxHxD` within it) is refused: libsimshim logs
  it and the limit keeps its default (the preset's, else MTLSimDriver's). `X86SIM_METAL_LIMITS` takes only `gpu`.
- `X86SIM_METAL_MAX_THREADS` past 512 also raises the width and height of `maxThreadsPerThreadgroup` to it (depth 64),
  so a group that size fits in one dimension, unless `X86SIM_METAL_THREADS_XYZ` sets them.
- The values in effect are logged once per process that makes a Metal device, in its translator log (`x86sim logs
  BUNDLEID`): `simshim: Metal limits: maxBufferLength 2048 MB (gpu), recommendedMaxWorkingSetSize 2048 MB
  (X86SIM_METAL_WORKING_SET_MB), ...`, each with where it came from (`MTLSimDriver's` when no switch set it).
- Where to set them: x86sim.env or the environment of the boot (`X86SIM_METAL_LIMITS=gpu x86sim start PHONE`), for
  every process of the phone (sim.env); or one app's launch environment (`x86sim launch --env
  X86SIM_METAL_MAX_BUFFER_MB=1024 BUNDLEID`, MCP `app_launch` `env`). As with the other libsimshim switches there is no
  per-device setting: they change what an app sees, which is a test's choice, not the phone's.

The `gpu` values are an iPhone GPU's (1024 threads, 32 KB) and what mtlvk backs: buffers are imported whole into
Vulkan (no 256 MB split anywhere below the client), and a pipeline's own `maxTotalThreadsPerThreadgroup` still comes
from metal2vulkan for that kernel (the smaller of it and the device's). libsimshim answers only the limits set, on
`MTLSimDevice` (simshim.c, `shim_mtllim_*`, `shim_lim_*`). Apps that need them: MLX (it refuses a buffer past
`maxBufferLength`, e.g. a 4B model's 303 MB embedding, and its copy kernels throw "Must use 1024 sized block" on a
512-thread pipeline). MLX also sizes its buffer cache and memory limit from `recommendedMaxWorkingSetSize`: at 0 it
counts itself over the limit at every step, so it frees its cache on every allocation and waits for all queued GPU
work before each new one (`Scheduler::wait_for_capacity`). mtlprobe checks that the device answers the limits its
switches set ("device limits as set", and a pipeline's maximum), and uses them when offered ("320 MB buffer",
"1024-thread threadgroup"). Off by default, as Apple's simulator; PARITY.md.

## Files

- `host/metalhostd/`: `metalhostd.m`, `vkmtl.m`, `vkmtl_proto.h`; binaries `host/metalhostd/arm64*/metalhostd`
  (from `build/mac-build-arm64-shims.sh`)
- `tests/metal/`: `mtlprobe.m` (binaries `tests/metal/arm64*/mtlprobe`), `run-probe-a64.sh` (the arm64 probe boot),
  `vision-frame.sh` (a Vision Pro boot fails on a black frame or a refused draw), `shaders/probe.metal` (the probe's
  kernels), `shaders/build.sh` (compiles them on Linux with `-target air64-apple-ios26.5-simulator`),
  `shaders/probe_metallib.h` / `probe_source.h` (embedded in mtlprobe), `shaders/captured/*.wire.metallib` (what
  MTLSimImplementation actually hands the device: one metallib per specialized function, see "Shader path")
- `host/simfb/simfb.c` (GPU-synced presents), `host/indigohid` (touch input, through Apple's SimulatorHID)
- `linux/mtlvk/` (Cargo crate; `src/main.rs`, `conn.rs`, `proto.rs`, `gpus.rs`, `udmabuf.rs`, `bufstate.rs`,
  `hang.rs`, `memstat.rs`; `src/bin/survey.rs`, the translator survey)
- `external/metal2vulkan` (branch `x86sim`): the translator and runtime, with our fixes
- `host/iosurfaced/iosurfaced.m` (com.apple.IOSurface.Remote)
- [protocols/METAL.md](protocols/METAL.md): Metal's XPC protocol and the VKMTL socket's wire format

## Shader path (stage 4)

- The client compiles everything to AIR itself: `newLibraryWithData` keeps the app's metallib on the client, and
  `newLibraryWithSource` runs the runtime's own MTLCompilerService (it works under Darling, ~0.5 s cold). Each
  `newFunction*` / pipeline creation sends the server (message 15) a **metallib of one function, already
  specialized** (function constants resolved by the client's compiler): file format 2.4, no OS fields, triple
  `air64-apple-ios13.0.0-simulator`, producer metalfe-32023.884. The server calls `-[device newLibraryWithData:error:]`,
  `-[library setOverrideTriple:@"air64-apple-macosx10.14.0"]` (for the Mac's compiler; we only remember it),
  `-[library newFunctionWithName:]`, and for the pipeline `-[device newComputePipelineDescriptorWithSerializedData:
  deserializationContext:]` (borrowed from Metal.framework's `_MTLDevice`, it doesn't use the device) then
  `newComputePipelineStateWithDescriptor:options:reflection:error:`. So `newFunctionWithName:constantValues:` never
  reaches the server here; it is implemented anyway (the three MTLFunctionConstantValues setters are swizzled in
  metalhostd to record values).
- metal2vulkan translates this AIR (Xcode 27.1's `metal -target air64-apple-ios26.5-simulator` = air64_v28, and the
  runtime compiler's) without changes. `mtlvk survey` over the runtime's metallibs (RTX 50 profile, constants zeroed):
  MTLSimDriver 12/12 (after our fix), CoreImage 60/60 kernels, QuartzCore 141/168 (13 tile kernels need tile
  attachments, 14 fragments need framebuffer-fetch formats: both are pipeline inputs, not refusals), RenderBox 54/60,
  MercuryPoster 36/44 (7 refusals: MSL 3.2 program-scope bindings `air.global_bindings`, not implemented by the
  translator; **43/44 since stage 5**, see below).
- Translator fix (the metal2vulkan x86sim branch): a `select` between two constant globals' addresses (blob pointers)
  was refused (`Lowering(Access) NotImplemented`); MTLSimDriver's `pvrtc4` decoder does it.
- Translator fixes (Spike 3.7, same patch): `[[front_facing]]` taken as an `i8` (RenderBox's specialized
  `path_interior_fragment`), and no `uvec4` units for 16-byte leaves (a `uint4` load from a buffer bound at a
  4-aligned offset read the wrong bytes: the wallpaper's ASTC texture).
- Translator addition (stage 5, same patch): MSL 3.2 program-scope bindings. MercuryPoster declares e.g.
  `texture2d<half, sample> t [[texture(10)]]` at program scope. That becomes an `externally_initialized` addrspace(2)
  global, plus an `!air.global_bindings` entry `!{"air.global_binding", @G, <node>}`. The node is an ordinary
  entry-parameter node with index -1, and the code reads the global with a whole-value load. The ABI decoder now
  keeps these (`AirAbi::global_bindings`). A canon pass (`canon/global_binding.rs`, before SCCP) replaces each load
  with a new entry parameter, one per binding (two globals on one binding share it). From there they bind like
  ordinary arguments at the node's index. Tests: an ABI decode test and
  `tests::engine_arena::a_program_scope_buffer_binding_reads_its_bound_buffer`. MercuryPoster survey: 43/44. The
  last one, `fluidity::fragmentShader`, needs framebuffer-fetch formats, which a pipeline supplies.

## Render path (stage 5)

- Pipelines: the server borrows `_MTLDevice`'s `newRenderPipelineDescriptorWithSerializedData:` and calls
  `newRenderPipelineStateWithDescriptor:options:reflection:error:`. VKMTLDevice sends `RPS_NEW`: the vertex and
  fragment function ids, 8 colour attachments (format, blending, factors, operations, write mask), depth/stencil
  formats, raster sample count, alpha-to-coverage/one, rasterization enabled, input topology, and the vertex
  descriptor (only the layouts its attributes use). mtlvk builds metal2vulkan's `RenderPipelineDescriptor`. The
  attachment formats are what the translator gets for framebuffer fetch. Depth-stencil states: `DSS_NEW`.
- Encoders: a render encoder records into its own list. `endEncoding` sends `C_RENDER_PASS` (with the store actions
  known by then: an Unknown action becomes Store, or MultisampleResolve if there is a resolve texture), the list
  (`C_RE_*`: pipeline, vertex/fragment buffers/offsets/bytes/textures/samplers (with LOD clamps), viewport, scissor,
  cull, winding, fill, depth clip, depth bias, stencil refs, blend colour, depth-stencil state, useResource, draws
  direct/indexed/instanced/base vertex/base instance), then `C_RE_END`. mtlvk replays this on the runtime's
  `RenderCommandEncoder`. Colour/depth/stencil resolve textures are passed through.
- Textures over memory: `TEX_NEW_BUF` (buffer id + descriptor + offset + bytesPerRow + IOSurface flag) serves
  `newTextureWithDescriptor:iosurface:plane:` and `-[MTLBuffer newTextureWithDescriptor:offset:bytesPerRow:]`.
  MetalSerializer's `validateIOSurfaceDescriptor` checks `bytesPerRow % [device iosurfaceTextureAlignmentBytes]`
  (and a read-only twin). Answering 0 failed every surface ("IOSurface validation failed"), so we answer 16.

## CoreAnimation on Metal (backboardd)

`X86SIM_METAL=backboardd`: backboardd's QuartzCore finds a device and switches its render server to Metal. In a
200 s boot it created 27 render pipelines and 0 failed. They include CA's image/colour-matrix/blend fragment
shaders and the iOS 26 glass shaders (`glass_background_no_bleed_lpf`, `glass_background_sdf_no_bleed_lpf`,
`variable_blur_*`, `downsample_blur_*`). The swapchain's three full-screen BGRA IOSurfaces (from simfb, created in
backboardd) become render targets over their own pages. No command buffer failed and no selector was
unimplemented.

- Compared with the software renderer the home screen is the same, except the dock, where Metal draws the glass
  platter and the software renderer draws nothing. Text/icon anti-aliasing differs by a few levels. (Before simfb
  waited for the GPU it copied the surface at `SFBSwapchainSwapSubmit`, while the GPU was still drawing it, and
  layers were missing.)
- CA passes no fence to `SFBSwapchainSwapAddSurface` (both extra arguments are 0 in `SimDisplay::finish_update`), and
  it never uses `SFBSwapchainAcquireSurfaceFence`. On a Mac the driver orders the host's reads after the GPU's
  writes (implicit IOSurface sync). **simfb now waits for real completion.** It overrides
  `-[MTLSimCommandBuffer commit]` in its own process (backboardd) to add a completed handler to every command
  buffer. A present copies the surface once every command buffer committed before its `SwapSubmit` has completed:
  the handler runs after mtlvk's `EV_CB_DONE`, and the surface's pages then hold the result. There is no fixed
  delay. That copy does not lock the surface (its lock would find no GPU work pending; the lock and unlock round trips
  to iosurfaced took 1.45 of the copy's 3.0 ms on WSL 2); the watchdog's copy, made before the work is done, does. A newer present supersedes a waiting one, and a 1 s watchdog copies anyway if completions stop. When the
  GPU then finishes that present after all (a long first draw), simfb copies it again if no newer present came
  (GitHub #309): the watchdog's copy may hold the surface's old content, or its top rows (the GPU's copy back from
  VRAM overtakes the CPU's top-down copy), and a screen that stands still presents nothing that would replace it.
- **Implicit sync for other processes.** A CPU reader's `IOSurfaceLock` waits on iosurfaced's per-surface count
  (docs/protocols/IOSURFACE.md). metalhostd counts a command buffer from its commit, before it answers "scheduled";
  backboardd's simfb also counts the surfaces its command buffers render to (the render passes' attachments) from
  backboardd's own commit until the completion reaches it, since backboardd answers a screenshot request
  (`CARenderServerRenderDisplay`, which XCUIScreen's screenshots and UIKit's snapshots use) without waiting for the
  GPU and the reader's lock could otherwise beat the commit to metalhostd.
- **Backpressure.** `SFBSwapchainSwapBegin` waits until fewer than `SIMFB_MAX_INFLIGHT` (default 1, 2 on Dozen (WSL 2))
  of the display's presents still wait for the GPU, at most `SIMFB_BEGIN_WAIT_MS` (default 100; 0 in either turns it
  off). On Apple's simulator the render server cannot start a frame before a swapchain surface is free; without the wait
  backboardd encoded frames as fast as the CPU went, and on a slow GPU (an AMD iGPU drawing an iPad's 1640x2360 frames)
  the queue grew to about 0.5 s of work, which was the lag. Measured there: submit-to-shown worst case 371-578 ms
  before, 27 ms after. On Dozen the boot makes it 2 unless the user set it (`boot/mod.rs` `gpu_defaults`, passed on
  through `sim.env`): backboardd encodes a frame while the last one is on the GPU, and Settings scrolled at about 43
  frames a second against 33 with 1, measured back to back (Intel Meteor Lake, WSL 2, 2026-12-17).
- CA renders only damaged regions into each of the 3 swapchain buffers (per-buffer damage shapes at
  `SimDisplay+0x6490`). That only works because our textures alias the surfaces' pages: what the GPU wrote last time
  is still there.
- Checked with interaction through x86Sim's touch input: app launches, scrolling, page swipes, home button, typing,
  repeated launch/scroll/swipe cycles.
- Settings' row icons draw with Metal. With software rendering they stay gray placeholders (iconservicesagent has
  no Core Image context without a Metal device, see the top of this file), which is why mksimdevice always gives
  iconservicesagent Metal.

### Draws nobody sees

An app's screen is a stack of full-screen views, and CoreAnimation paints each of them: a dragged Settings list starts
with six full-screen fills on top of each other, and five more that cover the last. Apple's GPUs shade no hidden opaque
fragment; other GPUs paint them all, a quarter of that frame's GPU time on an Intel laptop (every painted pixel costs it
the same, whatever the shader, format or layout: 25 a nanosecond at 1.95 GHz). mtlvk leaves them out: before it encodes a
render pass it looks for the draws that a later one paints over opaquely and as wide as the target (`linux/mtlvk/src/hidden.rs`).
metal2vulkan tells which pipelines can (`RenderPipelineDescriptor::opaque_shape`), from the functions' code and without
looking at a name: the position is a matrix times a vertex attribute, the fragment function returns its colour and does
nothing else. Every draw stays where a pass has depth, several attachments or samples, where one of its functions
writes memory, where the GPU may have written the vertices, and below a draw that may read the target.

## Robustness (mtlvk missing or dying)

- At boot: the boot runs in software if mtlvk doesn't start. If metalhostd starts without mtlvk, it stays in
  *refusing* mode: it holds the service names but cancels every client connection, so MTLSimDriver reports no
  device and processes render in software. It probes for mtlvk every 10 s and exits when it is back, so that
  launchd's next instance serves again.
- mtlvk dies during the boot: the boot's watch (`boot/mtlvk.rs` `watch`, `A64_MTLVK_WATCH=0` off) starts a new one
  on the same socket. metalhostd exits, from the main queue (an `_exit` from the reader thread crashed
  darlingserver). Every Metal client is aborted by MTLSimDriver ("Connection to SimMetalHost ... was lost": Apple's
  behaviour on XPC interruption) and restarted by launchd in software. Tested: the home screen came back about 20 s
  later, without the wallpaper and the glass dock, and touch still worked. Processes stay in software until they
  restart, even after mtlvk is back.

## Wallpaper (MercuryPosterExtension)

- It decodes its ASTC textures with MTLSimDriver's `astc` compute kernel into RGBA8 textures with 3 mips, makes
  texture views of them, and renders the `space::*` cylinder/arc/background pipelines plus `VariableBlurrer`.
- Texture views (`VKMTL_TEX_VIEW` = 22, all three `newTextureViewWithPixelFormat:` variants) were missing and left
  the planet black.
- It crash-looped making its snapshot until Darling's commpage got its cache-line bits (vImage computed rowBytes 0).
- Its speckle and magenta rim came from one ASTC texture: MTLSimDriver's `astc` kernel reads `uint4` blocks
  from a KTX mip bound at a 4-aligned offset, and the translator's `uvec4` view dropped the bind residual's low
  bits. 16-byte leaves now use four aligned words (`memory/leaf.rs`). Now it matches a Mac.

## metal2vulkan's runtime (metal2vulkan-runtime 0.2)

Upstream replaced its runtime on 2026-11-20 (metal2vulkan-runtime 0.2, the former metal2vulkan-rt); mtlvk has run on
it since 2026-11-23 (`linux/mtlvk/Cargo.toml` takes the crate from `external/metal2vulkan`). What that means for mtlvk:

- **Device**: an `Instance`, a physical device above the runtime's floor chosen as [GPU selection](#gpu-selection)
  says, `Device::new`. Lowerings and the pipeline cache live in `pipeline_cache_dir`:
  `$XDG_CACHE_HOME/metal2vulkan-rt` (`MTLVK_PIPELINE_CACHE=<dir>`, `0` for none; `MTLVK_PIPELINE_CACHE_MB` caps the
  lowerings, default 128). The registryID is Vulkan's vendor << 32 | device id.
- **Pipelines made when their state is**: the runtime answers a render or compute pipeline state's creation before
  the driver compiles it, and leaves the compile (`finish_pipeline`) to its consumer, on a thread of the consumer's.
  mtlvk queues every new state to two finisher threads, as Metal compiles a state when it is made; a state no
  finisher has reached yet is made by its first draw or dispatch, on the thread that encodes the command buffer (a
  first-use wait, `first_use_unfinished_waits` in the metrics `SIGUSR1` prints).
- **Indices**: textures and samplers sit at set-1 indices the consumer chooses. mtlvk grants both whole ranges and
  hands them out process-wide (one device for every phone), a released index again only after 5 s; constexpr
  samplers keep the index their state words took first. Sampler states are shared by descriptor across every
  connection (issue #295): Metal sampler objects with equal `SAMPLER_NEW` descriptors (all that reaches the GPU; the
  label and `supportArgumentBuffers` stay in metalhostd) are one runtime state at one index with one
  `gpuResourceID`, freed with the last object or its connection. One index per object ran the 3,999 out at ~31
  phones on one mtlvk. The indices in use go to `<socket>.state`, mtlvk.log's connect/close lines and
  `x86sim limits` (`usage.gpu_helpers`), which refuses a boot while a class has less than 5% free.
- **Memory**: blocks. A guest memfd mapping is one `import_host_memory` block; mtlvk's own buffers (mirrors, copies,
  staging) are Shared blocks. The VRAM proxy of a large IOSurface render target is filled from the surface's buffer
  once and copied back straight into it (`copy_from_texture_to_buffer`) after each command buffer that wrote it. On Dozen
  with an integrated GPU the copy back is the runtime's own kernel (`copy_texels_to_buffer`): Intel's Direct3D 12 driver
  takes 1.8 ms of GPU time for an iPhone's screen by the copy command and 0.4 ms by the kernel (Core Ultra 7 155U, about
  1.6 GHz). A discrete GPU keeps the copy command: with the kernel, command buffers that copy the screen back completed
  about 400 ms apart there (GeForce RTX 5070 Ti Laptop, WSL 2).
- **Old runtime knobs gone**: `MTLVK_RAYTRACING` (the runtime enables no ray tracing), `METAL2VULKAN_QUEUES` (one
  VkQueue), `MTLVK_MEMO_MB` (the runtime keeps 1,024 compiled contents), `MTLVK_TRIM_IDLE` (no spare command or
  descriptor pools to trim; NVIDIA's command memory stayed at 21 MB through a boot and nine apps).
- **x86Sim's runtime addition**: `Device::forget_idle_contents`, called by mtlvk's trim thread every
  `MTLVK_TRIM_EVERY` s for contents unused `MTLVK_PIPELINE_IDLE` s (default 300) that no live state holds (an ended
  app's pipelines).
- **Gaps**: kernels past the runtime's stage bound need a helper process (`serve_stage`) mtlvk does not run yet: such
  a compute pipeline fails and its dispatches are skipped (none met on the Duo's boot and nine apps). `MTLVK_MEMSTATS`
  prints the runtime's `Gauges` in place of the old spare counts and pipeline census.

## Next and known gaps

- Device builds' shaders (simshim, docs/WORKAROUNDS.md): a device-built metallib is retargeted to the simulator
  triple, and MTLCompiler lets fragment functions read colour attachments. Duolingo's Rive views draw with both.
  Metal orders a fragment's read of a colour attachment (framebuffer fetch, `[[color(n)]]`) after every earlier
  fragment at its pixel, the earlier triangles of the same draw included (as Apple GPUs do in tile memory).
  metal2vulkan orders it after earlier draws on every device, and within a draw on these devices:
  - the attachment feedback loop (it needs `VK_KHR_dynamic_rendering_local_read`; an RTX 5090 and a RADV iGPU): the
    read goes in place, ordered after the pixel's earlier writes by a by-region barrier inside the rendering, and in a
    pass of one layer and one sample a point, line or triangle list draw, direct or indexed, of at most 65,536
    primitives is drawn one primitive at a time with that barrier between them (the same on a device without the
    loop, through render pass objects' input attachments);
  - rasterization-order attachment access (on a device without the loop): ordered by the hardware, drawn whole;
  - coherent tile-image reads (`VK_EXT_shader_tile_image`, none of the lab's devices): ordered by the hardware.

  What stays unordered within one draw (`Metrics::unordered_fetch_draws` counts it): strips, indirect draws,
  indirect command buffers, mesh and patch draws, a pipeline that reads `[[primitive_id]]` (or the draw's base
  vertex without indices, or its base instance with more than one instance), draws past 65,536 primitives, fetches of
  colour 4 and up, and a layered or multisampled pass's draw through the feedback loop. Each split
  triangle costs about 0.75 µs of GPU time on an RTX 5090 and 4 µs on a Radeon iGPU (RADV): 3,600 overlapping
  triangles over 256x256 took 2.9 ms and 20 ms against 0.2 ms and 5.7 ms drawn whole. Rive's raster-ordering fills
  (Duolingo) are list draws of a few thousand triangles, so they are expected to draw as on Apple's GPUs (not yet run
  in x86Sim with this runtime).
- Not implemented: tessellation, tile and mesh pipelines (featureProfile 10001 has no tile shaders),
  `setVertexBuffer:...attributeStride:` (stride ignored), render pipeline reflection (nil).
- Partly: heaps hand out ordinary buffers and textures (their sizes are bookkeeping; `useHeap` is only logged);
  visibility results always answer "visible" (samples passed), which culls nothing. Indirect draws, viewport and
  scissor arrays (up to 16) and `newSharedEventHandle` are implemented.
- Private-storage buffers are host memory (shared) for now; Private textures are real device-local images.
- One mtlvk thread per connection executes requests in order; replies to sync calls wait behind earlier async work.
- Compute gaps: `setStageInRegionWithIndirectBuffer` (the encoder keeps its region), pipeline
  reflection (answered nil), binary archives, function pointers / visible function tables, private buffers live in
  host memory. Argument encoders write the shader's struct layout (GPU addresses, resource IDs); indirect dispatch
  and `setStageInRegion` work. (A texture's `gpuResourceID` is the runtime's resource ID.)
