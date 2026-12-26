# Retail devices: Apple's device firmware (experimental)

A retail device runs Apple's unmodified firmware for a real device, not the Simulator runtime: iOS on an iPhone 14,
macOS on a MacBook Air, watchOS, tvOS and the others below, all 27.3.1. It sits beside the simulator devices. The
launcher, the hub and the CLI list, start, stop, show and delete it as they do any device, and it is drawn and driven
through the same frame ring and input socket.

**It is experimental.** It is newer and less tested than the simulators, a device takes far more disk and memory than a
simulator device, and much of what a simulator device has (accessibility, simctl app commands, erase, clone) it has not
([Not done yet](#not-done-yet)). Each firmware is downloaded from Apple on your computer, by you, as a simulator runtime
is; x86Sim ships no file of it.

What runs it is iDroid's `ikernel` (`external/idroid`, x86sim's fork, branch `x86sim`), a clean-room stand-in for
XNU. It runs the firmware's own processes (launchd, SpringBoard, backboardd and about 200 daemons) as Linux processes
and answers their system calls. Their arm64 code runs under dynarmic (`external/dynarmic`), as a simulator device's
does under libarm64jit. The x86-64 port is iDroid's `kernel/jit.cpp`. Apple's simulator has nothing like this, so it
is recorded as "differs" in [PARITY.md](PARITY.md).

## The firmwares

| Device | Firmware | Download from Apple | On disk, prepared | Offered |
|---|---|---|---|---|
| iPhone 14 (`iPhone14,7`) | iOS 27.3.1 (24C101) | 10.9 GB | about 22 GB | yes |
| iPad mini, 6th generation (`iPad14,1`) | iPadOS 27.3.1 (24C101) | 10.6 GB | about 21 GB | yes |
| Apple Watch Series 9 (`Watch7,1`) | watchOS 27.3.1 (24S320) | 5.0 GB | about 12 GB | yes |
| Apple TV 4K, 3rd generation (`AppleTV14,1`) | tvOS 27.3.1 (24K330) | 5.0 GB (the whole update: Apple publishes no restore IPSW for it) | about 13 GB | yes |
| HomeView (`HomeAccessory17,1`) | 27.3.1 (24V690) | 7.4 GB | about 14 GB | yes |
| MacBook Air, M1 (`MacBookAir10,1`) | macOS 27.3.1 (26C91) | 13.7 GB | about 30 GB | yes |
| Apple Vision Pro, M2 (`RealityDevice14,1`) | visionOS 27.3.1 (24N340) | 12.3 GB | about 21 GB | no: it does not reach its home screen (it waits for the headset's motors and cameras); `x86sim firmware fetch` still takes it |

While a firmware is prepared its download and the prepared system are on disk together, so a fetch needs both free
(the iPhone's: 33 GB); it says so and stops before it downloads when there is not that much room. The download goes
once the system is prepared. Every device of a firmware shares that system; a device itself takes what it writes
(a few GB after some use).

## Using one

From the AppImage, or from a checkout after `make retail` (which builds what the AppImage packs: `ikernel`, `fwprep`,
`gpu/` and the guest's helpers, build/retail.sh). The hub's **Add device** has a Retail family whose versions are the
firmwares; it says that they are experimental and how large each is before you press Download.

```sh
x86sim firmware fetch iPhone14,7              # says it is experimental and the sizes, then 10.9 GB from Apple's CDN, prepared into runtimes/retail (~22 GB)
x86sim device create --retail phone1          # or --model "iPhone 14 (retail)"
x86sim start phone1                           # Home Screen in ~55-65 s (a new device's first boot: ~155 s)
x86sim --phone phone1 screenshot shot.png
x86sim --phone phone1 tap 719 1772            # device pixels; swipe, home, button side|volup|voldown, type
x86sim --phone phone1 install App.ipa         # an unencrypted .ipa or .app, through the guest's installer
x86sim --phone phone1 audio record --secs 5 out.wav
x86sim stop phone1
x86sim device delete phone1
x86sim firmware list [--json] | delete iPhone14,7
```

In the hub a retail device is listed with the others ("iPhone 14 (retail)", "iOS 27.3.1"). Its screen and sound
stream, and touches, buttons and keys from the page reach it. A Watch that has blanked its display at rest wakes at the
first tap, which ikernel turns into a press of the Digital Crown; the taps after it go through as usual. Its page shows
the panels of the groups of commands it
has ([Parity](#parity)): Accessibility, network capture, Web Inspector, Simulate and Location, not yet Features or watch
pairing. `x86sim device list --json` (MCP `phones_list`) gives it `"kind": "retail"`, and its platform is the
firmware's: `ios` (iPhone, iPad), `watchos`, `tvos`, `macos`, `xros`, and `homeos` for HomeView (tvOS underneath, but a
touchscreen without a Siri Remote). The page's controls follow it, as for a simulator of that platform: an Apple TV's
Siri Remote panel and remote buttons (TV, volume, mute, Back, Play/Pause), a watch's Digital Crown (press and turn) and
side button; a Mac and HomeView have no device buttons there (a Mac's keyboard and mouse, HomeView's screen). What only a
simulator can do (a watch's hand gestures: the simulate group) is left out. The app commands and the agents'
commands that name elements work on an iPhone or iPad as on a simulator ([x86Sim's guest parts](#x86sims-guest-parts)):

```sh
x86sim --phone phone1 launch com.apple.Preferences
x86sim --phone phone1 snapshot                # the same lines as a simulator's
x86sim --phone phone1 tap General
x86sim --phone phone1 spawn ifconfig lo0
```

**What the AppImage carries for it** (build/release/appimage.sh, in its `bin/`): `ikernel` and `fwprep`, built from
x86sim's fork of iDroid; `gpu/`: `gpu-host`, its compile helper `reims-vgpu-compile` and `libreims_vgpu.so`, built from
reims-vgpu and iDroid's patches on x86Sim's metal2vulkan, and the guest's Metal driver for each platform
(`reims-graphics.bundle`); `guest/` and `guest-mac/`: the guest's daemons (`idroid-dns`, `idroid-installd`,
`idroid-location`, the Mac's `idroid-mac-input`) and its sound driver (`iDroidAudio.driver`). The Metal drivers, the
daemons and the sound driver are iOS and macOS programs. All but the installer are taken from iDroid's release APK,
pinned by its sha256 in build/retail.sh, and built by iDroid's CI from the tag of that release; the installer is built
by x86Sim from its fork, as its own guest parts are ([below](#x86sims-guest-parts); `licenses/idroid-guest-SOURCE`
says which is which). All of it is GPL-3.0-or-later (iDroid) or GPL-2.0-or-later
OR LGPL-3.0-or-later (reims-vgpu); `licenses/` has the texts, [NOTICE](../NOTICE) the sources. Together about 16 MB
more in the download. x86Sim's own guest parts ([below](#x86sims-guest-parts): openurl, libsimshim's loading part, libsimax,
built for real iOS; about 1 MB) are in its `host/`, as the simulator's are.

## How it fits

| Piece | Where | What |
|---|---|---|
| Firmware | `x86sim firmware`, core `retail/mod.rs`, `retail/ipsw.rs` | Only the restore IPSW's members a boot needs (System volume, OS cryptex, device tree), fetched by HTTP range from Apple's CDN (zip64 directory, resumed, CRC-checked). `fwprep install` then prepares `runtimes/retail/<model>_<version>_<build>/root`: it unpacks the System volume and cryptex, patches the shared cache, writes the IOKit registry and makes a Data volume template. Written after only by a boot while none of its devices runs: `fwprep cache -root` brings the shared cache's code patches up to date in it (else each device's first boot copied the whole cache, 6 GB, into its overlay to patch it there) |
| A device | `var/device-a64-<name>/` with `retail.json` | `sim.env` (screen, UDID, ring) as a simulator device has it; `volume/upper` is its Data volume and every other write, an overlay over the firmware's root; `disks/disk0s1` is its own (sparse) disk image; its device identity (serial, UUIDs) is made by ikernel at its first boot. Erase, clone, saved states and the pool's members are copies of this folder ([below](#a-devices-copies)) |
| Its boot | `x86sim ctl retail run DIR` (comm `x86sim-retail`), core `retail/run.rs` | A user and mount namespace (no privileges) mounts the overlay at `DIR/root`. ikernel is pid 1 of a PID namespace of its own: stopping the boot ends every process of the device, never matched by name (guest processes call themselves SpringBoard, backboardd, ... as a simulator device's do). launchd's reboot() restarts it |
| Screen and input | core `retail/panel.rs` | ikernel's panel link (a Unix socket in the run dir) is bridged into the device's frame ring, in simfb's layout ([protocols/SIMFB.md](protocols/SIMFB.md)), so screenshots, the stream and `x86sim wait` read it unchanged. simhid's text commands on `data/simhid.sock` become touches, buttons (home, side, volume) and a hardware keyboard. A Mac has a mouse instead of a touchscreen ([below](#a-macs-mouse)) |
| Battery | `retail/run.rs` | ikernel's battery link gets a full battery on AC power |
| Video | core `retail/video.rs`, `retail/libav.rs` | The guest's video on the host's GPU ([below](#video)) |
| x86Sim's guest parts | core `retail/guest.rs`, `caps.rs` | openurl, libsimshim's loader and libsimax in the device, built for real iOS from the simulator's sources ([below](#x86sims-guest-parts)) |
| Launcher | core `instance.rs`, `devlife.rs` | `Instance::retail`. The boot stands in for launchd_sim: state, processes, memory, uptime and home detection work as for a simulator device. The simulator liveness probe is skipped |

## GPU

A retail device draws with the host's GPU where it has one, through iDroid's path (`external/idroid/gpu/README.md`):

- The guest's Metal driver, `reims-graphics.bundle` (reims-vgpu's paravirtual Metal device), sits in the device's
  root at `/System/Library/Extensions`. iOS's Metal loads it for the `RgfxAccelerator` service ikernel's registry
  shows with `--gpu`.
- ikernel carries the driver's IOKit calls to `gpu-host` over a socket (`x86sim-<device>-gpu.sock` in the run dir).
- `gpu-host` (a child of the boot) runs reims-vgpu's library on x86Sim's metal2vulkan, on Vulkan, on the device
  that the device's `x86sim gpu` setting picks. It is the same choice the simulator phones make
  (`MESA_VK_DEVICE_SELECT` tells the library; its log, with `REIMS_VGPU_LOG=info`, names the pick). `cpu` means
  software rendering: ikernel's own renderer is faster than lavapipe. What it costs (an iPhone 14, one boot each,
  2026-12-25): the Home Screen 71-74 s after the start instead of 45-64 s on Dozen; SBRendererService (the posters'
  renderer) finds no Metal device and crashes five times at the boot; the status bar on a black band and no glass.
  Idle afterwards is about the same: 7-12 % of a core from the fourth minute on, 10-15 % on Dozen. Four early boots
  without a GPU had WeatherFace extensions starting again every few seconds at 100-140 % of a core each around the
  fifth minute; two later ones had not, and the cause is not known. The list of GPUs comes from mtlvk: without it a
  boot says so (`retail: no GPU list`) and draws in software. On Dozen, gpu-host keeps the GPU awake
  between frames as mtlvk does (`GPU_KEEPALIVE_MS`, 10 ms; `MTLVK_GPU_KEEPALIVE_MS` sets it).
- Frames come back over ikernel's panel link into the frame ring. There is no window, and the library is built
  headless.

`build/retail.sh` builds the library and gpu-host from the sources and patches iDroid pins
(`external/idroid/scripts/gpu-sources.sh`, `gpu/patches/`), the library on x86Sim's own metal2vulkan
(`external/metal2vulkan`, at the commit this tree pins), the one the simulator's mtlvk runs on. That metal2vulkan
carries iDroid's whole metal2vulkan series (`gpu/patches/metal2vulkan`, 98 patches), merged with x86Sim's own
commits: iDroid's correctness fixes (extended-range blends in the shader where Vulkan's blend does not cover Metal's,
own-input reads, tiling) are what render Safari's pages whole, and x86Sim's floor (a Vulkan 1.2 device through its
promoted extensions, tessellation, layered output, large points, Bresenham lines, maintenance4, cache control and the
swapchain enabled where reported) is what takes Dozen, by default, with no switch. It also holds `BGR10_XR` in
`A2B10G10R10_UNORM_PACK32` where `A2R10G10B10` does not render (Dozen), and stores nowhere a masked-out color beside
a blended second output, its own or one an extended-range blend needs. The library's patches of x86Sim's own
(`build/retail-patches/reims-vgpu/`) read metal2vulkan's newer counters, and give the device no host-memory limit:
gpu-host's memory map is the guest's surface window (1 GiB), which metal2vulkan would otherwise hold all of an
integrated GPU's memory to. gpu-host runs in the device's own scope, so a device's cap (`X86SIM_MEM_MAX`,
`x86sim limits device NAME mem_max=...`) and the slice's (`X86SIM_TOTAL_MEM_MAX`) bound it, not the whole computer;
with neither set nothing does, as for a simulator phone's mtlvk. The Metal driver is taken from iDroid's release, pinned by its sha256 and checked against
the library's wire version ([WORKAROUNDS.md](WORKAROUNDS.md)). `X86SIM_RETAIL_GPU=0` boots with software
rendering.

## A Mac's mouse

The hub's page sends a Mac every mouse event as the pointer's place with the buttons held there (`hello`'s `mouse`),
which becomes ikernel's absolute pointer: hover, left, right and middle button, double click, drag. The wheel scrolls
where the pointer is: a notch 3 of ikernel's units (120 points), a touchpad one for one with the picture. Modifiers go
as they are pressed; the right Ctrl is Control (an Apple keyboard has its own), the left one Command, as on every device.

- **A finger** (a touchscreen, `x86sim tap` and `swipe`) presses the left button where it is; two fingers scroll.
- **Several viewers** share the one pointer. Who holds a button has it alone until the button is up; a viewer that goes
  away lets go of it.
- **The cursor** is not in the picture (macOS draws it on a layer of its own; neither is it in screenshots). The panel
  link gives its image, and the viewer's own pointer takes that shape over the screen, so there is one, without the
  stream's delay. The link does not say which point of the image points. `retail/panel.rs` learns that for each image
  the first time the pointer rests on it, and the shape changes from then on.
- **From the command line:** `x86sim --phone mac pointer at 0.5 0.5`, then `pointer click right`; MCP `sim_pointer`.

## Video

An iPhone's H.264 and HEVC, and a Mac's H.264, HEVC, VP9 and AV1, are decoded by the host's GPU, on the device the
guest draws with. Everything else about a movie (file, clock, sound, drawing) stays in the guest.

- **In the guest**, ikernel registers decoders of its own with VideoToolbox (`external/idroid` `kernel/avc.cpp`): in
  `videocodecd` on an iPhone; on a Mac in Safari's GPU process, QuickTime Player, Photos and Quick Look. They are
  guest code, which ikernel maps into those programs (`avc_image.cpp`). The addresses they hook are a table by shared
  cache (`kernel/avc.h`): 27.2.1 and 27.3.1 of the iPhone 14 and the MacBook Air. Another firmware needs its row, and
  until then decodes in software.
- **On the host**, `retail/video.rs` is the other end of their socket (`<device>/avc.sock`). It uses the system's
  FFmpeg, libavcodec 58 to 63 (FFmpeg 4.4 to 9), loaded at run time: NVDEC on NVIDIA, VA-API on AMD and Intel.
  x86Sim ships no codec. FFmpeg reads the bitstream, the GPU decodes; a stream the GPU does not take is refused.
- **What is offered**: the boot has the GPU decode one picture of each codec and passes ikernel the options for those
  that worked. Without libavcodec, a VA-API driver or a decoder, or with `X86SIM_RETAIL_VIDEO=0`, the guest decodes in
  software, as before.
- **The decoder process** (`x86sim ctl retail video`, a child of the boot) starts with the first video and ends 30 s
  after the last. If it dies, the videos it had fail and the next one starts another. Its log, a line a session, is
  `<state>/video.log`.
- **Copies**: one. The GPU copies a decoded picture into the memory of the IOSurface it is for, which gpu-host shares
  with the guest (over the socket instead where a surface's rows are padded, and always on an iPhone). None would need
  the decoder's own picture as the surface's Vulkan image: gpu-host would have to import it (CUDA external memory, or
  a VA-API DMA-BUF) in place of the shared memory, and tell the guest that the CPU cannot read it.

Measured 2026-12-23 on a Ryzen 9800X3D with an RTX 5090, macOS and iOS 27.3.1, cores of the whole device, in software and on the
GPU (one boot each, 7-12 s readings; the clips are 1080p30):

| | GPU | Software | On the GPU |
|---|---|---|---|
| Mac, the Aerial screen saver (4K 10-bit HEVC, 30 pictures/s) | RTX 5090 | 2.8 | 0.9 |
| the same | AMD iGPU | 3.2 | 1.3-1.5 |
| Mac, Safari, H.264 | RTX 5090 | 1.7 | 0.8 |
| Mac, Safari, HEVC | RTX 5090 | 1.4 | 0.8 |
| Mac, Safari, VP9 or AV1 | RTX 5090 | not played | 0.8 |
| iPhone, Safari, H.264 | RTX 5090 | 1.3 | 0.8 |

The Aerial movies play in the screen saver; on the desktop they stand still and cost nothing either way. VA-API copies a
picture with the CPU (0.35 cores for the 4K movie, 0.05 on NVIDIA).

## Measured (WSL 2, 14 cores, 23 GB, Intel iGPU through Mesa Dozen)

- Firmware fetch and prepare: ~4 min download (~50 MB/s), ~1 min `fwprep install`.
- Boot to the Home Screen (the launcher's "running"):
  - a new device's first boot: 142-155 s (iOS builds its caches; the icons fill in over the next 90 s);
  - later boots without the translation cache: 52-67 s;
  - with the cache: 29-35 s.
- Memory, 40 s after the Home Screen, with the cache and the GPU: 4.9-5.1 GB in the boot's cgroup
  (`x86sim-retail-<pid>.scope`; anon 4.0 GB over ~146 processes). A simulator iPhone beside it: 4.4 GB (anon 1.1
  GB, 57 processes, most of them native). What is in the anon memory: about a third the translator's
  (`[anon:a64:*]`: code ~550 MB, link and block records ~430 MB, dispatch tables ~140 MB), the rest the guest's
  memory and ikernel's own; even a small daemon holds ~13 MB of it. The boot sets glibc's malloc to two arenas and
  a 128 KB trim (`GLIBC_TUNABLES`; `X86SIM_RETAIL_MALLOC=0`: glibc's defaults), and ikernel gives freed malloc pages
  back at once (`IDROID_MADV_FREE_NOW=0`: not). Without the cache, PSS was 10.3-10.4 GB.
- With the GPU on Dozen: ~51 fps scrolling Settings (2.3-2.4 cores for the whole device) and ~38 fps swiping Home
  Screen pages (1.7 cores); idle 0.06 cores. That was x86Sim's metal2vulkan before iDroid's series was merged into it
  (Safari's pages drew clipped then). The merged one draws as fast (2026-12-19, its library and the fork's swapped on
  the same device, alternating fresh boots): Settings' first scroll 150 s after boot 42.6-44.3 fps at 3.2-3.4 cores
  merged, 40.8-45.4 at 3.1-3.4 the fork's; later scrolls of the same boot 48.6-49.3 fps at 2.6-2.7 merged, 47.1-48.2
  at 2.8-2.9 the fork's; Home pages ~40 fps at 1.6 cores both. Measured within 2 min of a boot, Settings scrolls at
  35-38 fps at 4-4.9 cores on either: the daemons that start after the Home Screen (Spotlight, maild, dasd) take
  about 2 cores then. After ikernel is rebuilt, the first boots also translate afresh (its build ID keys the
  translation cache). Scrolling Settings, Preferences takes ~0.75 cores, backboardd ~0.7,
  gpu-host ~0.6 and the launcher's frame bridge ~0.2. Software rendering: 22-23 fps swiping, and it draws no wallpaper
  or glass.
- With jetsam (below), 10 min after boot: 51-61 processes, the cgroup 2.7-3.4 GB (anon 1.9-2.1 GB), idle 0.07
  cores, ~50 fps scrolling Settings. Using what it reclaimed costs a relaunch: Settings opened after a reclaim took
  3.3-3.4 cores while it scrolled (2.3 without jetsam), and opened during the first minutes after boot, ~4 cores.
- Stop: under a second; no ikernel process is left.

## Jetsam

A phone's kernel keeps every process in a jetsam band, tracks the dirty state of the daemons launchd lets exit when
clean, and kills the idle band first when memory runs short. ikernel answered those calls and kept nothing; with
`IDROID_JETSAM_DIR` (the boot sets it to `<state>/jetsam`) it keeps them and writes them out
(`external/idroid/kernel/jetsam.h`), in the format of x86Sim's Darling records:

- `jetsam/<pid>`: band, dirty flags (1 tracked, 2 allows idle exit, 4 dirty), user data, `PRIO_DARWIN_BG`, darwin
  role, memory limit (MB). From posix_spawn's jetsam attributes (launchd's bands and limits), memorystatus_control
  (RunningBoard's bands; the task limit, high-water mark and memlimit properties), proc_info DIRTYCONTROL
  (`proc_track_dirty`, `proc_set_dirty`, `proc_get_dirty`, `proc_clear_dirty`) and setpriority
  (`PRIO_DARWIN_PROCESS`, `PRIO_DARWIN_ROLE`);
- `suspended/<pid>` while RunningBoard has it suspended (pid_suspend);
- `exe/<pid>`: its executable.

`<pid>` is the pid in the device's PID namespace. The boot runs the simulator phones' jetsam policy
(`core/src/services/jetsam.rs`, [ARCHITECTURE.md](ARCHITECTURE.md#jetsam)) over these, in a thread, on the
processes of its scope, and kills with SIGKILL only processes still in it. launchd starts what it kills again on
demand, as on a phone. What it reclaims, with the simulator's `X86SIM_JETSAM_*` knobs:

- extensions suspended for `EXT` s (10): widget and poster extensions (not the wallpaper's poster);
- apps RunningBoard has suspended for `APP` s (30), the most recent one for `LAST` s (90). On a retail device only
  suspension counts: it has no openurl to ask SpringBoard, and an app playing in the background is backgrounded but
  not suspended. Apps are executables under `/Applications/`, `/private/var/containers/Bundle/Application/` or
  `/System/Library/CoreServices/`: daemons in .app bundles (identityservicesd.app) are daemons;
- daemons launchd tracks and lets exit when clean, clean and CPU-idle for `IDLE` s (30); daemons app opens use
  (`HOT`, and on a retail device also those every Settings open starts) for `IDLE_HOT` s (600) while the phone was
  touched lately, and all daemons while an app is in front. Each relaunch within a minute of a kill doubles that
  executable's grace; one back at once twice is kept.

Never: SpringBoard, backboardd, PosterBoard, InputUI, the widget renderer, launchd, untracked daemons, and anything
not in the boot's scope (gpu-host, the boot itself). The memory limits are recorded but not enforced: with the
translator's ~13 MB in every process, a widget extension's 30 MB would kill it at once. `X86SIM_RETAIL_JETSAM=0`
turns it off. Its kills are in the boot's log (`retail: killed ...`); ikernel's log says who else sends SIGKILL
(launchd, RunningBoard).

## Dozen with dual-source blending (WSL 2)

That machine's Dozen (`~/.local/share/x86sim/dozen`, which `~/.profile`'s `VK_ADD_DRIVER_FILES` names for every simulator
phone and retail boot) is built from x86sim/mesa `4221a1365f` plus one commit, `t3/dzn-dual-src` (`dualSrcBlend`,
one dual-source attachment; Direct3D 12 blends a second output on render target 0 alone), with the same meson
options; `SOURCE` beside it says so. It is no package: nothing updates it but a hand build. The retail library no
longer needs it (iDroid's series blends a second output in the shader where the device has none); a simulator
phone's mtlvk takes it at its next start. With it, from 2026-12-21 (x86sim/mesa#5) until x86sim/metal2vulkan#18,
Safari's pages on a retail iPhone ended in "A problem repeatedly occurred": Core Animation's `path_blit_frag_lph`,
`buffer_image_blit_frag_lph` and `radial_2ep_frag_lph` in WebKit's GPU process blend into `BGRA10_XR` beside two other
colors, and the second output that blend took on a device with `dualSrcBlend` does not fit Direct3D 12's one
dual-source attachment, so they were refused. The library now blends them within that attachment. Before it, this
Dozen without dual-source blending (below) was the way around it; no setting hides the feature. Before it (sha256 `3efb0b4b...a155451`):
`libvulkan_dzn.so.pre-dualsrc` and `SOURCE.pre-dualsrc`. To go back, in one step that leaves running processes
their library:

```sh
D=~/.local/share/x86sim/dozen; cp -p $D/libvulkan_dzn.so.pre-dualsrc $D/.l && mv -f $D/.l $D/libvulkan_dzn.so && cp -p $D/SOURCE.pre-dualsrc $D/SOURCE
```

## Saved translations

ikernel's `--jit-cache <scratch>/retail-jc-<firmware>-gpu|cpu` is on by default (`X86SIM_RETAIL_JITCACHE=0`: off).
There is one cache per rendering mode, because ikernel patches the shared cache's code differently for each.

- **Training:** SpringBoard saves its translations of the shared cache's range (~290 MB, 1.15 million blocks)
  45 s after it starts, and again 2 min later.
- **Loading:** the next boot's first process maps them as libarm64jit maps its AOT image: dynarmic's
  `shared_image`. The relocated code is a file every process maps MAP_PRIVATE, and the blocks are a static index,
  so no process holds a copy of either. Every process it forks inherits the mapping.
- **Why this layout is stable:** ikernel is static and boots without ASLR (`ADDR_NO_RANDOMIZE`), so the layout is
  the same every boot and the image is reused as it is.
- **The key:** the dyld cache's UUID, ikernel's GNU build ID, and the CPU's features.
- **What is never saved:** blocks with host calls (dynarmic's rule), so ikernel's random PACGA key is never in the
  image.

The first version copied the image into the first process instead. That made the warm boot 254 s: every forked
process dirtied the inherited pages, memory reached 21 GB, and the host swapped.

## Memory overhead

A retail device runs a real iPhone's daemons, so the guest's own memory (~1.1-1.5 GB of anon) is what iOS asks for.
What x86Sim adds is the overhead: the translator's `[anon:a64:*]`, the host heap and other host anon (ikernel's,
gpu-host's, the frame bridge's) and the shared cache image's copy-on-write pages. Measured as overhead per process
(that total over the device's processes), at 10 min after the Home Screen and after opening Settings and Safari
(apple.com, wikipedia.org), with Settings' fps and the boot time beside it (2026-12-20, WSL 2):

| | Settings | Boot | Overhead, 10 min | After use |
|---|---|---|---|---|
| before | 51.3 fps / 2.8 cores | 30.4 s | 1301 MB / 73 = 17.8 MB | 23.0 MB |
| a variant remap keeps the image's code | 51.5 / 2.5 | 30.5 s | 1175 MB / 71 = 16.5 MB | 22.2 MB |
| idle processes drop their own translations | 49.6-50.1 / 2.8-3.0 | 30.3-30.5 s | 742 MB / 70 = 10.6 MB | 16.2-16.7 MB |
| and trim the host heap after it | 50.1-53.2 / 2.4-2.8 | 28.2-30.4 s | 9.9-10.8 MB | 15.7 MB |
| and gpu-host's jemalloc purges on its own | 49.6 / 2.9 | 30.4 s | 657 MB / 70 = 9.4 MB | 14.9-15.1 MB |

What each does:

- **A variant remap** (ikernel `70e8990`). cameracaptured runs without the GPU, so its exec maps the shared cache
  again as the CPU variant. Unmapping the old one was one invalidation over the whole cache, which dropped every
  image block, and the process translated it all again into 84 MB of private copies. Now only the pages whose code
  differs between the variants are dropped (63 pages).
- **Idle drop** (ikernel `53fa4da`, dynarmic `9e5cffc5`). Every process has a helper thread that reads its CPU time
  every 20 s. After two minutes under 1% of a core, it drops the blocks the process translated itself (dynarmic's
  `Jit::DropLiveTranslations`): their code pages go back, and their records (descriptors, links, fastmem sites,
  relocations, the fast dispatch table) are freed. The shared image stays. Guest threads are held out of translated
  code for it; if one is inside, the drop waits for the next tick. What the process runs again is translated again:
  per reading, 78-94 drops in 57-65 processes, and 14-19 of them woke and dropped again, 22-38 MB of code translated
  twice. Neither the fps nor the boot moved. The SpringBoard trainer keeps its blocks until its image is saved.
- **Heap trim** (ikernel `ced8c35`): `malloc_trim(0)` after a drop hands the freed records' pages back from glibc's
  arenas. The host `[heap]` after use went from 464 MB to 400 MB.
- **gpu-host's jemalloc** (`core/src/retail/run.rs`): reims-vgpu's Rust allocations are jemalloc's, which purges
  freed pages only as it allocates again, so an idle gpu-host kept them. The boot sets `_RJEM_MALLOC_CONF`
  (background threads, dirty pages back after 1 s) unless it is set already. gpu-host held 10-30 MB less.

Not changed:

- **The translator's tables** (`lfmap`, `fastdispatch`, `slmap`). They are already sized to each process's own
  blocks and zero-filled, so untouched pages cost nothing. The fast dispatch mask is baked into the shared image's
  dispatcher code, so it cannot differ between processes without a second image.
- **gpu-host's glibc heap**: 58-70 MB at 10 min, 126-194 MB after use. It is Mesa's and the driver's, and gpu-host
  trims it only after a heavy pipeline compile (reims-vgpu `heap_trim.rs`). Trimming it when the GPU goes idle too
  would need a change to the GPU sources.

Switches, all for ikernel (the boot passes the environment on):

- `IDROID_IDLE_DROP=0`: no drop. `IDROID_IDLE_TICK` (s, 20) and `IDROID_IDLE_DROP_TICKS` (6) set the idle time.
- `IDROID_IDLE_TRIM=0`: drop, but no heap trim.
- `IDROID_IDLE_LOG=1`: log each drop (`jit: NAME pid N idle: dropped its own translations (K KB of code)`), each drop
  put off, and each helper's start. A helper that cannot start is always logged.

Reading the fps: the WSL 2 host is a 15 W laptop CPU (Core Ultra 7 155U). Under load it falls from ~4.7 GHz to 2.7-3.5
GHz within about 30 s. At the same average clock, one Settings reading still varies by about ±4 fps, and a warm
machine reads ~43 fps for every build. Compare builds in alternating fresh boots, and log the clock
(`typeperf "\Processor Information(_Total)\% Processor Performance"` on the Windows side).

## Network, sound, apps

- **Network:** the boot publishes the host's network beside the device's root as iDroid's Android app does
  (`retail/net.rs`). That is `network-v4`, with the default route's address, mask, gateway and interface, and
  `network-dns`, with resolv.conf's servers (systemd-resolved's upstream ones behind its stub). iDroid's guest
  `idroid-dns` answers name lookups through ikernel and gives configd en0's service. Sockets are the host's.
  Safari loads pages.
- **Location:** a fix goes over ikernel's battery link at boot (`X86SIM_RETAIL_LOCATION=lat,lon`, else Apple Park).
  On an iPhone and iPad iDroid's guest `idroid-location` hands it to locationd as its simulated location and switches
  Location Services on once per device. Apps still ask the user. iOS sets the time zone from it (Set Automatically),
  in some boots within minutes; until then it is UTC.
- **Sound:** ikernel's speaker link becomes an output stream of the device's simaudio service, run in the boot as
  a simulator boot runs it (`retail/audio.rs`). So the hub's sound, `x86sim audio record` and the host's playback
  (`X86SIM_AUDIO=1`) work as for a simulator device.
- **Apps:** `x86sim install` hands an `.ipa` or `.app` to iDroid's guest installer, idroid-installd, through its
  inbox (`retail/install.rs`). The device's root is reached through its ikernel's `/proc` root, because the
  overlay is only in the boot's mount namespace. The daemon makes the containers, signs unsigned code ad hoc and
  has LaunchServices register the app alone with its plug-ins, as installd registers an install (an app with
  ExtensionKit extensions, or one that does not take, through a rebuild of LaunchServices' database, some 30 s).
  Such an app has its app groups (the same group folder and shared defaults in the app and in a process of its
  extension's group), its URL schemes (`openurl` with its scheme opens it) and its document types; only
  LaunchServices' record of its group folders stays empty, which installd fills (FileProvider reads it).
  FairPlay-encrypted App Store apps are refused. The installer is x86Sim's fork's, built here
  (`build/mac-build-arm64-shims.sh idroid-installd`, committed as `host/idroid/arm64-iphoneos/idroid-installd`).
- **Guest components:** idroid-dns, idroid-location and the speaker's HAL driver come from iDroid's release APK,
  pinned by sha256, as the Metal driver does ([WORKAROUNDS.md](WORKAROUNDS.md)). The boot copies them into
  the device's root where they differ and registers the daemons (`fwprep job`). x86Sim's own are
  [below](#x86sims-guest-parts).

## x86Sim's guest parts

A simulator device's app commands and agent tools run on x86Sim's own programs inside the device. A retail device (an
iPhone's or iPad's firmware) runs the same programs, built from the same sources for real iOS, so the same commands
work on it (core `retail/guest.rs`):

| Part | Source | In the device | What it serves |
|---|---|---|---|
| openurl | `host/openurl` (own.m: no CoreSimulatorBridge) | `/usr/libexec/x86sim/openurl`, the launchd job `com.x86sim.openurl` (user mobile), HOME `/private/var/mobile` | launch, terminate, listapps, appinfo, get_app_container, openurl, spawn, ui, status_bar, pasteboard, keychain, locale, privacy, push, location, addmedia |
| libsimshim | `host/simshim/compat/simshim_load.c`, `simshim_net.c` and `simshim_rwi.c`, the parts of libsimshim that load x86Sim's libraries, record an app's connections and give webinspectord a debugger socket | `/usr/lib/x86sim/libsimshim.dylib`, in every program | loads libsimax where UIKit is, libsimnet into a third-party app whose capture is on, as on a simulator; in webinspectord listens at `/private/var/x86sim/rwi.sock` |
| libsimax | `host/simax` | `/usr/lib/x86sim/libsimax.dylib` | the accessibility reader: snapshot and every command that names an element; its sockets in `/private/var/x86sim/ax` |
| libsimnet | `host/simnet` | `/usr/lib/x86sim/libsimnet.dylib` | network capture (`net`, MCP `net_*`): an app's URLSession requests and the mock rules, in `/private/var/mobile/x86sim-net` |

- **Programs and requests.** The boot copies the parts into the device's root where they differ and writes openurl's
  job into `/private/var/idroid/LaunchDaemons`, from where iDroid's `fwprep job` registers it in launchd's cache. Core
  reaches openurl's queue and answers (`tmp/x86sim-openurl`, `var/log/x86sim-openurl.log`) in its HOME, the mobile
  user's `/private/var/mobile`, through the running device's root (`/proc/<ikernel>/root/<device>/root/...`; while the
  device is off, its overlay's upper folder). That is the device's data to core (`devlife::data`), as a simulator
  device's `data/` is: preferences, logs, staged files, the app commands' answers. Paths the device answers with
  (containers) are made paths here the same way (`devlife::host_path`). A real iOS has no inotify: openurl waits on a
  FIFO beside its queue, which core writes a byte into after each request (iOS empties that `tmp` early in a boot:
  openurl makes the FIFO again when it is gone). `spawn` runs a program of the device's system (a path, or a name in its PATH) or a
  file here, copied into openurl's HOME for the run: the device sees none of the host's files.
- **Libraries.** ikernel's `--insert-library` puts libsimshim into every program's `DYLD_INSERT_LIBRARIES`, beside
  the library iDroid itself inserts into a few programs; `X86SIM_AX_DYLIB` and `X86SIM_AX_DIR` (ikernel's
  `--system-env`) tell it where libsimax is and where its sockets go, `X86SIM_NET_DYLIB` and `X86SIM_NET_DIR` where
  libsimnet is and network capture's folder (`x86sim-net` in the device's data, as on a simulator). Its test for a
  third-party app (`shim_app_exe`) takes a real iOS's `/private/var/containers/Bundle/Application` as well as a
  simulator's `data/Containers/...`. A connection's bytes come from Darwin's `TCP_CONNECTION_INFO`, which ikernel
  answers from Linux's `TCP_INFO` (a simulator's from a Linux system call under libarm64jit). `X86SIM_RWI_SOCKET` is
  webinspectord's debugger socket: a real iOS's webinspectord makes no listener (it takes its debuggers from
  lockdownd), so libsimshim makes one once its relay is set up (`-[RWIRelay setup]`) and hands each connection to the
  relay as lockdown's are handed (`_RWITCPConnection`, `_RWIRelayClientTCPConnection`, `addPendingClientConnection:`):
  the same messages as a simulator's socket, which core's `rwi.rs` reaches through the device's root. The boot turns
  Web Inspector's setting on (`RemoteInspectorEnabled` in the mobile user's `com.apple.webinspectord`), as a
  simulator has it. A path to such a socket is longer than a socket
  address takes: core connects through the folder's descriptor (`/proc/self/fd/N/<name>`).
- **The build** needs no Xcode: `x86sim dev setup sdks --firmware iPhone14,7` makes `sdks/iPhoneOS.sdk` from a prepared
  firmware: link stubs from its shared cache (the OS cryptex's `dyld_shared_cache_arm64e` and its subcaches), the
  headers of the macOS SDK the same command downloads, and for UIKit, WebKit and the other iOS-only frameworks that
  SDK's `System/iOSSupport` (Mac Catalyst's iOS headers). Then `SDK_IOS=$PWD/sdks/iPhoneOS.sdk
  X86SIM_PLATFORM=iphoneos build/mac-build-arm64-shims.sh simshim openurl simax simnet` builds `host/<part>/arm64-iphoneos`
  with clang and ld64.lld, as every other `host/` part. ld64.lld links arm64 only; a library gets a second slice with
  an arm64e header (the same code: it signs no pointers, and ikernel runs arm64e code with the keys off), since dyld
  loads only arm64e libraries into Apple's own programs. Each is signed ad hoc with rcodesign, openurl with its
  entitlements: a real iOS reads them from the signature. The builds are committed, as the simulator's are
  ([LINUX-BUILD.md](LINUX-BUILD.md)); no Apple file is.
- **What a device can do** is one table in core, `caps.rs`: a group per set of commands (apps, spawn, settings, ax,
  network, web_inspector, features, clock, simulate, log, debug, tests, pairing). A simulator device has them all; a
  retail device those its guest parts serve. A command or MCP tool of a group the device lacks fails at once with exit
  3 and says why (`x86sim ui: not on a retail device yet (...)`); the hub shows a panel or a toolbar button when the
  device has its group (`caps` in `GET /api/phones`: Rotate needs simulate). Its Logs panel shows a retail device's
  own logs: ikernel's, gpu-host's, launchd's in the device and openurl's.

## A device's copies

A retail device is its folder (core `retail/copies.rs`), so its copies are copies of the folder, as a simulator
device's are:

- **clone, saved save / restore, a pool's members**: `cp -a --reflink=auto` (reflinks where the file system has
  them; a full copy on ext4: 2.5 GB in 16 s for an iPhone that ran for a day), in a user namespace of its own: the
  overlay's whiteouts are character devices 0/0, which only there an unprivileged copy can make. The copy leaves the
  last boot's run state and the `.identity` marker behind and gets a UDID of its own, so its first boot makes a
  hardware identity of its own (serial, MLB, ECID, MAC addresses, platform UUID; ikernel drops MobileGestalt's cache of
  the old): a clone and its source run at once as two phones.
- **erase**: the overlay emptied and the Data volume's disk the firmware's again, as a new device's; the UDID and the
  hardware identity stay, as a phone's do through an erase.
- A device used to carry a copy of the firmware's whole shared cache (6.1 GB of its upper folder): `fwprep job`, run
  on its overlay at every boot, opens every cache file for writing to bring its code patches up to date, and overlayfs
  copies a file up for that alone, patches made or not. The boot now has `fwprep cache -root` bring them up to date
  once in the firmware, while none of its devices runs, and drops such a copy from a device's overlay where it is the
  firmware's (an iPhone's upper folder: 8.7 GB to 2.6 GB).

## Parity

Every command of `x86sim help` on a retail iPhone 14 (27.3.1), next to a simulator iPhone 14 (iOS 27.3), 2026-12-25.
**works**: as on the simulator, the same text and JSON (what differs is said). **not yet**: the device refuses it at once
(exit 3, `not on a retail device yet (...)`, core `caps.rs`) or, where marked, fails otherwise; what is missing. **cannot**:
meaningless or impossible on real iOS, and why. Commands that act on no device (`runtime`, `dev`, `account`, `build`,
`repos`, `version`, `update`, `ctl`) are left out.

| Command | Retail | What, or what is missing |
|---|---|---|
| **Devices** | | |
| `check` | not yet | exits 1 on a running retail device: its checks are a simulator's (which one fails is not looked at yet) |
| `wait home` | works | input counts as taken once the panel link to ikernel is open and its display has sent frames (the simulator's: SimulatorHID registered); then openurl's app list and simax's SpringBoard, as on a simulator |
| `wait app` | not yet | not tried |
| `wait still` | works | |
| `device models`, `list`, `create --retail`, `delete`, `path` | works | `list` says the firmware's system (`iOS (retail)`, `tvOS (retail)`, ...), `--json` `"kind": "retail"`; `prune` not tried |
| `firmware list`, `fetch`, `delete` | works | retail devices only |
| `logs [label]` | works | the log files in the device's data: openurl's (the firmware's daemons log through logd, not into files: "A program's logs") |
| `logs BUNDLEID` | works | its os_log and NSLog as on a simulator, through libsimshim's formatter (`--relaunch`, `--follow`; `launch --oslog`); its last crash from ikernel's log (the crash line, registers, frames not symbolicated, its last messages), where a simulator shows the translator's: the firmware's ReportCrash writes no report. Not: what logd stored (see `log`) |
| `erase`, `clone` | works | a copy of the device folder with its own UDID and, at its first boot, its own hardware identity; erase keeps both ([A device's copies](#a-devices-copies)) |
| `ui`, `status_bar`, `pbcopy`, `pbpaste`, `keychain reset`, `locale` | works | through openurl in the device (devctl.m), the same answers; a new device's languages are `en` where the simulator's are `en-US`. A `status_bar` override outlives a reboot on a retail device (SystemStatus keeps it; `status_bar clear` ends it), not on a simulator |
| `pbsync` | not yet | not tried: it needs the host's desktop clipboard (a display), which the test host had not; refused the same way on a simulator there |
| `timezone` | works | at once on a running device, as Settings > General > Date & Time sets it: Set Automatically off in timed (CoreTime), then tzlinkd points `/var/db/timezone/localtime` at the zone (libutil's `tzlink`; entitlements com.apple.timed, com.apple.tzlink.allow). A simulator takes its zone at the next boot; a retail device that is off is refused |
| `pair`, `unpair`, `pair_activate`, `pair_set`, `list pairs` | not yet | CoreSimulator's pairing; a retail iPhone and watch would pair over IDS and Bluetooth, which nothing carries between two devices yet |
| `env` | works | each step at once on a running device, as on a simulator (`show` too) |
| `saved` | works | save (12 s), list, restore (8 s; the restored device is a new phone with its own UDID and hardware identity, as a simulator's restore has its own UDID), delete. `saved test` runs XCTest (`test`: not yet) |
| `fidelity` | not yet | reads `high (... 3x)`; `fast` (drawn at 2x) is the simulator's screen scale, not tried |
| **Agents** | | |
| `snapshot` (`--diff`, `--all`, `--json`, `--compact`, `--ocr`) | works | the same lines and JSON; `--json` and `--compact` checked |
| `find` | works | |
| `tap TARGET`, `type TEXT`, `type --into`, `fill`, `key`, `scroll`, `scroll-to`, `swipe up\|down\|left\|right\|home\|back` | works | answer with the screen after it, as on a simulator. A hardware keyboard is connected from the boot on, as on a simulator, so no software keyboard covers a field (`fill` took the keyboard's search key for Settings' search bar while one did) |
| `long-press TARGET`, `drag`, `set-value`, `ax-action` | works | Settings (a switch set and checked, activate and escape), SpringBoard (an icon's menu, Control Center dragged down). In Safari a long press on a page's text selects it (Copy, Look Up, Translate, Find) and the page stays (2026-12-25, Dozen; before x86sim/metal2vulkan#18 WebKit's GPU process aborted there with "Metal failed to build render pipeline", the Dozen section's cause) |
| `wait-for`, `expect` | works | |
| `app-state` | works | the pid launch answers; front app / foreground of view services: see `open URL` |
| `ps` | works | PIDs are the guest's own (ikernel records each process's beside its jetsam records), as launch, pidof and launchd's log give them |
| `press BUTTON` | not yet | not tried (`home`, `button` work) |
| `open URL` | works | the front app is the app (ChronoKit's widget renderers, in front on a retail device, are never it now) |
| `ax-inspect`, `ax-audit` | works | |
| `keyboard` | works | `keyboard [status]`, `keyboard hardware connect|disconnect|toggle` (connected from the boot on, kept across boots, as on a simulator), `keyboard software toggle` sends the consumer key a simulator's Cmd-K sends (not tried) |
| `flow run`, `flow shrink`, `flow record` | works | as on a simulator. Settings' list on a retail iPhone still grows in the first seconds after its launch, so a flow's first tap can land on a row that moves; shrink then follows that failure. A crash during a step is seen as on a simulator: the crash mark is the pid and place of the app's newest crash line in ikernel's log |
| **Display and input** | | |
| `view`, `open`, `serve` | works | the hub shows the panels of the groups the device has (`caps`) |
| `screenshot` (`--fresh`, `--populated`, `--json`, `--scale`, `--marks`, `--target`) | works | |
| `tap X Y`, `swipe X1 Y1 X2 Y2`, `type`, `key`, `home`, `lock`, `button` | works | device pixels, over iDroid's panel link |
| `pinch`, `pan2`, `dismiss`, `raw` | not yet | answer 0; what they do in the device not checked |
| `openurl URL` | works | |
| `app BUNDLEID` | works | |
| `crown` | not yet | a retail Watch: not looked at |
| `rotate`, `orientation`, `appswitcher` | works | as on a simulator, the same answers: `orientation` prints the device orientation, `rotate left|right` turns it from the current one by the simulator's tables, through the panel link's orientation sensor (the phone held that way; a simulator's goes through BackBoardServices); `appswitcher` is the home button pressed twice. The hub's Rotate button and its Simulate panel are there too |
| `shake` | not yet | a real iOS finds a shake in the accelerometer's samples; it did not ask the panel link for them here (accelerometer samples sent anyway went unseen), and the simulator's UIKit takes a notification of its own, which a real iOS has not |
| `memwarn` | not yet | iOS's memory warnings come from the kernel's memory status events (EVFILT_MEMORYSTATUS), which ikernel takes but never sends |
| `biometric` | not yet | Face ID and Touch ID go through the Secure Enclave; a simulator's are SimulatorHID's, which a retail device has not |
| `gamepad`, `standby`, `gesture`, `trackpad` | not yet | the panel link's game controller (IDGD/IDGP) is not wired up yet; the rest are not on the link |
| `pointer` | works | a retail Mac's mouse ("A Mac's mouse"); an iPad's not tried |
| `fps` | works | |
| `inspect` | works | as on a simulator: its pages and JSContexts (`--list`, MCP `web_targets`), an inspector session on one (MCP `web_eval`, `web_console`, `web_dom`, `web_network`; WebKit's own frontend in the browser) |
| **Apps** | | |
| `install` | works | through iDroid's idroid-installd ("Network, sound, apps"); unencrypted apps only. It answers once FrontBoard can open the app, so a `launch` right after works as on a simulator. A small app: 0.9 to 2.7 s, one with a share extension 1.4 s (35.5 and 31.7 to 41.7 s while the installer rebuilt LaunchServices' database for each app) |
| `uninstall` | works | the icon leaves the Home Screen and listapps without a restart; a system app is refused (exit 3). iDroid's installer installs without installd (the bundle in a container of containermanagerd's, then a rebuild of LaunchServices' database), and InstallCoordination drops an uninstall there (NSCocoaErrorDomain 4097), so it goes the other way: core removes the app's bundle and data containers from the device's disk (root's in the device, the host's here), then openurl unregisters the app alone (0.2 s; a rebuild of LaunchServices' database, some 30 s, where that does not take) |
| `launch` | works | arguments, `--env`, `--console` and `--terminate-running-process` as on the simulator (an app launched again with `--console` while it runs keeps its pid on both) |
| `terminate`, `listapps`, `appinfo` | works | appinfo's and get_app_container's paths are the device's files through its root while it runs |
| `get_app_container` | works | app, data and group containers |
| `push`, `privacy`, `location`, `addmedia` | works | the same answers; `location` (`set`, `start` a route, `run` a scenario, `clear`) is the simulated location of locationd (CLSimulationManager), as on a simulator: iDroid's idroid-location hands locationd the boot's fix and is not asked again |
| `bgtask`, `motion`, `camera`, `bluetooth`, `nfc`, `haptics`, `arkit` | not yet | group features: their libraries and host stand-ins are not built for real iOS |
| `clock`, `catchup` | not yet | group clock: the simulator's translator slows every clock in the device; ikernel's own clock would have to be slowed |
| `log stream --app` | works | the app relaunched with its os_log formatted into a file, as on a simulator |
| `log stream`, `log show` | not yet | group log: the firmware has no `log` tool. A client of LoggingSupport (what Apple's `log` is) in the device composes a program's own messages since ikernel answers `p_uuid` (iDroid#9), but not those from the shared cache's images, two thirds of them (`<compose failure [shared UUID]>`): its format strings, `/private/var/db/uuidtext/dsc/<UUID>`, are never made; diagnosticd starts for a live stream but passes on nothing ("A program's logs") |
| `pidof` | works | |
| `debug`, `profile` | not yet | group debug: LLDB and the sampler work through libarm64jit; ikernel's dynarmic has its own |
| `audio` | works | |
| `gpu` | works | ("GPU"); in this survey's lab it failed for want of a linux/mtlvk build |
| `translator` | cannot | its settings are libarm64jit's; a retail device runs dynarmic under ikernel (`X86SIM_RETAIL_ARGS`) |
| `documents` | works | list, add, remove: Files' storage in the device's data |
| `capture`, `record`, `compare` | works | `capture`'s video needs the frame keeper, as on a simulator |
| `net` | works | as on a simulator: `capture --relaunch`, `log`, `show`, `mock`, `clear` (the same records of the same app's URLSession requests on both); MCP `net_capture`, `net_log`, `net_request`, `net_mock` |
| `xcresulttool` | not yet | group tests |
| `spawn` | works | a program of the device's system (`ifconfig`; a real iOS has no shell) or a file here, copied in; runs as mobile (uid 501; a simulator's as 0); host paths among the arguments are not passed through |
| `install_app_data`, `logverbose`, `monitor`, `diagnose`, `icloud_sync`, `darwinup` | not yet | not tried |
| `getenv` | not yet | answers "not found": it reads launchd_sim's environment, which a retail device has not |
| `upgrade` | cannot | a retail device's system is the firmware its overlay lies on, and what it wrote is only valid over that firmware: refused (exit 3) with the way there is, a new device on another firmware (`device create --retail --model ...`) |
| `io screenshot` | works | `io recordVideo` not tried |
| **Tests** | | |
| `test` | not yet | group tests: XCTest runs in the simulator runtime |
| **Limits** | | |
| `limits`, `limits set`, `limits device`, `limits check`, `start`, `stop`, `restart`, `pause`, `resume` | works | |
| `recover` | works | SpringBoard or backboardd restarted (back in 63 s / 41 s): the firmware has no launchctl, so the SIGKILL `kickstart -k` has launchd send is sent in the device (openurl), and launchd starts the job again; `via` says `kill` |
| **Pool** | | |
| `pool` | works | `pool up --model "iPhone 14 (retail)"`: its template a retail device booted once, its members copies of it (3.2 s), each a phone of its own; take, release (`--reset erase` copies it again), down. Until a member has run, it counts 9.5 GB a member |
| **Tools** | | |
| `mcp` | works | each tool of a group the device has not answers the same refusal |
| `aot` | cannot | the simulator's pre-translated image; a retail device keeps ikernel's own saved translations ("Saved translations") |

## A program's logs

The firmware has no `log` tool, and launchd points daemons' and apps' stdout and stderr at /dev/null. ikernel's
`--stdio-log NAMES` (program names, comma-separated, as `--only` takes them) copies what those programs write to
fd 1 and 2 into ikernel's log (`var/run-a64-<device>/ikernel.log`, lines `[NAME PID fd N] ...`). With
`OS_ACTIVITY_DT_MODE=1` in their environment their os_log and NSLog messages go there too, levels and
categories included; ikernel adds a `--guest-env` to the programs `--only` names. `X86SIM_RETAIL_ARGS` passes the
options to a boot (an app's own os_log needs none of this: `x86sim logs BUNDLEID --relaunch`, as on a simulator):

```sh
X86SIM_RETAIL_ARGS="--only AppStore --guest-env OS_ACTIVITY_DT_MODE=1 --stdio-log AppStore" x86sim start <device>
```

`--only` also narrows `--log`'s detail to those programs. A daemon launchd starts through xpcproxy may not get the
environment variable; its writes to fd 1 and 2 are copied all the same. launchd's own log is in the device's
`volume/upper/private/var/log/com.apple.xpc.launchd/launchd.log` (failed service lookups, spawns, exits);
launchd's disabled services, `volume/upper/private/var/db/com.apple.xpc.launchd/disabled.plist`.

What `log stream` / `log show` need, as found with a LoggingSupport client in the device (OSLogEventStore /
OSLogEventLiveStream, the classes Apple's `log` uses; entitlements com.apple.private.logging.diagnostic and .stream):
logd stores every process's messages with the sender's process image, which it takes from `proc_pidinfo`'s `p_uuid`
(flavors `PROC_PIDUNIQIDENTIFIERINFO` 17 and `PROC_PIDT_BSDINFOWITHUNIQID` 18: the main executable's LC_UUID, which
ikernel answers since iDroid#9; before, zeros, and no message composed, nor had a process name). A program's own
messages compose now, with their process names (one minute of `show`: 21430 such lines, an app's every message).
Still missing are the shared cache's format strings, `/private/var/db/uuidtext/dsc/<cache UUID>`: two thirds of the
lines read `<compose failure [shared UUID]>`. logd writes the uuidtext of a program's own image (the folders 00 to FF)
but no `dsc/`, on the firmware nor in the device; logd and logd_helper walk the installed caches for it
(`_dyld_for_each_installed_shared_cache`, `_dyld_shared_cache_for_each_file`), and why that makes nothing under
ikernel is not found yet. A live stream brings up diagnosticd, which passes on nothing in 10 s while an app logs
every 2 s.

## A Mac in use

Measured 2026-12-23 on a MacBook Air (M1) with macOS 27.3.1, a Ryzen 9800X3D and an RTX 5090.

- **Services.** iDroid's fwprep leaves out agents a guest does not need. Some of them other programs wait for: Photos could
  not open its library, its widget stayed grey, the App Store and Games could not connect, Podcasts had no shows. They
  start on demand now. A grey, empty or "Cannot Connect" app: look for `failed lookup` in the guest's
  `private/var/log/com.apple.xpc.launchd/launchd.log`, and for the service in `macDisabledAgents`.
- **Forty of Apple's apps** open without a crash of their own. TV and Music show error -42408 (FairPlay); with `fairplayd`
  they hang instead, so it stays off. `diagnostics_agent` and `mobileactivationd` crash now and then.
- **The first launch after a boot:** Contacts, Notes, Dictionary and Reminders 1.4-2.3 s (2.4-3.3 before the saved
  translations held what forty apps run). A window dragged on its own: 59-60 frames a second. Beside other windows it
  sticks to their edges, as on any Mac.
- **A click in an app is slow.** A card in Weather takes about 1.2 s on the RTX 5090 (0.9-1.8), 1.7-1.9 s on the
  processor's own graphics. It is the app's main thread, busy with ordinary SwiftUI layout at 1.0-1.5 instructions a
  cycle: its translated code does not fit a core's 1 MB cache and is fetched again tens of millions of times. Steady loops
  run at 3.3. Tried without gain: linked import stubs (kept, they were meant to be), a hand-written objc_msgSend, longer
  blocks (side exits), the hot blocks side by side. Not tried: smaller blocks, their exits elsewhere.
- **Menus** open after about 150 ms, nearly the same each time: not looked into.

## Not done yet

- **Web pages, what is left:** apple.com, en.wikipedia.org and github.com draw on Dozen with no pipeline refused
  (2026-12-25; before x86sim/metal2vulkan#18 they ended in "A problem repeatedly occurred", the Dozen section's
  cause). WebKit's GPU process has a buffer-to-texture copy into a two-plane `RGB10A8_2P_XR10`
  texture refused (`TexelPitch`) and an `ASTC4x4LDR` texture (Dozen samples no ASTC). JavaScript-heavy pages load:
  apple.com, tv.apple.com, wikipedia.org's search, github.com and nytimes.com (2-5 cores for the whole device for
  about 50 s while nytimes.com loads cold). They ended with "A problem repeatedly occurred" until ikernel applied a
  guest IC IVAU at once (`external/idroid` kernel/jit.cpp): JavaScriptCore rewrites JIT code and runs it on the same
  thread, which had gone on with the old translation.
- **The App Store** opens (2026-12-19, on a device in use and on a new one, the second a minute after its first boot
  ended): its What's New and Personalized Ads sheets, then Today, which says "Cannot Connect" (the store's own
  servers). Its pages are requested without the media token the store wants: AMS makes that token with Mescal,
  which FairPlay signs, and FairPlay finds no hardware here ("Mescal Failed: Failed to fetch hardware info";
  ikernel has no `com_apple_driver_FairPlayIOKit`), or takes a Private Access Token from networkserviceproxy, which
  fwprep leaves out of launchd's jobs and disables. Put back in by hand, networkserviceproxy is reached but its
  token never comes (30 s, no network connection of its own). FairPlay is the device's hardware identity, which this
  device does not imitate. Its launch is in launchd's log
  (`<device>/volume/upper/private/var/log/com.apple.xpc.launchd/launchd.log`, "Successfully spawned AppStore").

- **The Weather widget** says Unavailable, and stays so. With a location and Weather's authorization it asks for the
  forecast, but the request must be signed with Mescal, which FairPlay does with the phone's hardware identity ("Mescal
  Failed: Failed to fetch hardware info"), as the App Store's.
- **Blank icons and widgets that fill in** (iPhone, RTX 5090, host at load 30-50): a new device's first boot
  shows the Home Screen after ~75 s, its icons one by one over the next ~45 s and its widgets, white until then, last
  (seven first boots: complete 100-150 s after the start, the same with jetsam off). Later boots have both ~27 s after
  the start. Settings' first open draws grey squares for its row icons for ~15 s, a second open none. `x86sim
  screenshot --populated` waits for all of it ([AGENT-TOOLS.md](AGENT-TOOLS.md)). For minutes after a first boot
  iconservicesagent and the widget and poster extensions work on for galleries that are not on screen (StandBy's
  posters; RunningBoard ends some with "Error during snapshotting").
- **chronod crashes once in some boots** (SIGTRAP, ~10 s after it started): QuartzCore's `query_displays` aborts when
  backboardd has no display for it yet. launchd starts it again at once; the widgets come that much later.
- **A wallpaper that is black at first**, on a GPU without ASTC: PosterBoard's screen-sized snapshot (ASTC 4x4) is
  refused; the live poster draws over it a few seconds later.
- **The guest's Mach-Os** of iDroid's (the Metal driver, the daemons, the HAL driver) are iDroid's builds. x86Sim
  builds its own without Xcode ([x86Sim's guest parts](#x86sims-guest-parts)); iDroid's C and Objective-C ones could be
  built the same way, not tried.
- **Commands not there yet:** [Parity](#parity).
- **Host limits:** a retail boot is not in the limits queue; it only checks available memory.
- **Firmwares:** one of each device ([The firmwares](#the-firmwares)), 27.3.1. A Vision Pro boots as far as RealityKit's
  render server, then waits for headset hardware (cvcalibrationd for the IPD motor and its factory calibration,
  realitycamerad for the cameras), so it is not offered.
- **The guest's own programs** (Metal driver, daemons, sound driver) are iDroid's v0.12.0 release builds while ikernel and
  fwprep follow iDroid's main branch; a new iDroid release with other guest parts is a new pin in build/retail.sh.
