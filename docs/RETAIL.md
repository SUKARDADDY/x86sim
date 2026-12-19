# Retail devices: Apple's iPhone firmware

A retail device runs Apple's unmodified iPhone firmware, iOS 27.2.1 for the iPhone 14 (`iPhone14,7`), not the
Simulator runtime. It sits beside the simulator devices. The launcher, the hub and the CLI list, start, stop, show and
delete it as they do any device, and it is drawn and driven through the same frame ring and input socket.

What runs it is iDroid's `ikernel` (`external/idroid`, x86sim's fork, branch `x86sim`), a clean-room stand-in for
XNU. It runs the firmware's own processes (launchd, SpringBoard, backboardd and about 200 daemons) as Linux processes
and answers their system calls. Their arm64 code runs under dynarmic (`external/dynarmic`), as a simulator device's
does under libarm64jit. The x86-64 port is iDroid's `kernel/jit.cpp`. Apple's simulator has nothing like this, so it
is recorded as "differs" in [PARITY.md](PARITY.md).

## Using one

```sh
make retail                                   # build/retail/target/{ikernel,fwprep} (build/retail.sh)
x86sim firmware fetch iPhone14,7              # ~10.8 GB from Apple's CDN, prepared into runtimes/retail (~22 GB)
x86sim device create --retail phone1          # or --model "iPhone 14 (retail)"
x86sim start phone1                           # Home Screen in ~55-65 s (a new device's first boot: ~155 s)
x86sim --phone phone1 screenshot shot.png
x86sim --phone phone1 tap 719 1772            # device pixels; swipe, home, button side|volup|voldown, type
x86sim stop phone1
x86sim device delete phone1
x86sim firmware list [--json] | delete iPhone14,7
```

In the hub a retail device is listed with the others (model "iPhone 14", OS "iOS 27.2.1"). Its screen streams, and
touches, buttons and keys from the page reach it. `x86sim device list --json` (MCP `phones_list`) gives it
`"kind": "retail"`.

## How it fits

| Piece | Where | What |
|---|---|---|
| Firmware | `x86sim firmware`, core `retail/mod.rs`, `retail/ipsw.rs` | Only the restore IPSW's members a boot needs (System volume, OS cryptex, device tree), fetched by HTTP range from Apple's CDN (zip64 directory, resumed, CRC-checked). `fwprep install` then prepares `runtimes/retail/<model>_<version>_<build>/root`: it unpacks the System volume and cryptex, patches the shared cache, writes the IOKit registry and makes a Data volume template. Never written after |
| A device | `var/device-a64-<name>/` with `retail.json` | `sim.env` (screen, UDID, ring) as a simulator device has it; `volume/upper` is its Data volume and every other write, an overlay over the firmware's root; `disks/disk0s1` is its own (sparse) disk image; its device identity (serial, UUIDs) is made by ikernel at its first boot |
| Its boot | `x86sim ctl retail run DIR` (comm `x86sim-retail`), core `retail/run.rs` | A user and mount namespace (no privileges) mounts the overlay at `DIR/root`. ikernel is pid 1 of a PID namespace of its own: stopping the boot ends every process of the device, never matched by name (guest processes call themselves SpringBoard, backboardd, ... as a simulator device's do). launchd's reboot() restarts it |
| Screen and input | core `retail/panel.rs` | ikernel's panel link (a Unix socket in the run dir) is bridged into the device's frame ring, in simfb's layout ([protocols/SIMFB.md](protocols/SIMFB.md)), so screenshots, the stream and `x86sim wait` read it unchanged. simhid's text commands on `data/simhid.sock` become touches, buttons (home, side, volume) and a hardware keyboard |
| Battery | `retail/run.rs` | ikernel's battery link gets a full battery on AC power |
| Launcher | core `instance.rs`, `devlife.rs` | `Instance::retail`. The boot stands in for launchd_sim: state, processes, memory, uptime and home detection work as for a simulator device. The simulator liveness probe is skipped |

## Measured (t3wsl: WSL 2, 14 cores, 23 GB)

- Firmware fetch and prepare: ~4 min download (~50 MB/s), ~1 min `fwprep install`.
- Boot to the Home Screen (the launcher's "running"): 155 s for a new device's first boot, which builds its caches;
  52-67 s for later boots.
- A booted device takes 12-16 GB on this host (PSS: about 200 processes, each translating its own code). `start`
  refuses below 9.5 GB available (`X86SIM_LIMITS=0` overrides).
- Stop: under a second; no ikernel process is left.

## Saved translations (experimental, off)

`X86SIM_RETAIL_JITCACHE=1` passes `--jit-cache <scratch>/retail-jc-<firmware>` to ikernel. SpringBoard saves its
translations of the shared cache's range (~290 MB, 1.15 million blocks) 45 s after it starts. The next boot's first
process loads them before guest code runs, and every process it forks inherits them. The key is the cache's UUID,
the ikernel binary and the CPU's features. Blocks with host calls are never persisted (dynarmic's rule), so ikernel's
random PACGA key is not baked into saved code.

Measured, this made the warm boot **slower**: 254 s instead of 52-67 s. The load takes 13 s in launchd, and every
forked process dirtied the inherited pages (block links), so memory went to 21 GB and the host swapped. It stays off
until it is done the way libarm64jit's image is:

- a relocated image mapped shared and file-backed (dynarmic's `shared_image`);
- per-executable sets, or a common set trained across processes, instead of one process's whole cache;
- a load that does not sit on launchd's critical path.

## Not done yet

- Guest networking: the Weather widget says "Unavailable" (ikernel's `--wifi-socket`; iDroid's app bridges
  Android's network).
- Sound (ikernel's audio link is served at `x86sim-<device>-audio.sock`; nothing reads it yet), the camera, the
  location, and the motion sensors (all are links ikernel has).
- GPU rendering: frames are software-rendered by ikernel. The GPU path (reims-vgpu plus x86sim's
  metal2vulkan/mtlvk) was not attempted.
- simhid commands without a panel-link equivalent: wheel, orientation, shake, biometric, gamepad. The hub's
  rotation and Face ID controls do nothing on a retail device.
- App install (`x86sim install`), simctl-style app commands, the accessibility reader and the pools are simulator
  features: they refuse or do nothing on a retail device.
- Host limits: a retail boot is not in the limits queue (it only checks available memory).
- One firmware: iPhone 14, iOS 27.2.1. fwprep knows others (an Apple Watch's); x86Sim's table lists one.
