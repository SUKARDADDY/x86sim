# Resource limits

x86Sim checks the host's limits before every boot, whatever starts it: the web hub, the MCP server (`sim_start`,
`sim_restart`, the pool), `x86sim start`, `x86sim pool up`, `x86sim test` (its clone pool), the stand-in `xcodebuild`
(through `x86sim test`), and `x86sim ctl boot` started by hand. Each device also runs in a systemd user
scope with its own caps.

## Host-wide limits

Set once for the whole machine, in `~/.config/x86sim/limits.env` (`x86sim limits set`, or the web hub's
Settings › Limits, owner only; the badge on the Devices page opens it). `x86sim.env` in a checkout and the environment
override the file, in that order. `X86SIM_LIMITS_CONFIG` names another file in its place.

| Setting | Default | What |
|---|---|---|
| `X86SIM_MAX_DEVICES` | `0` (no limit) | Devices running at once, from every entry point and every checkout or worktree of this user |
| `X86SIM_COUNT_WATCHES` | `1` | A running Apple Watch counts toward `X86SIM_MAX_DEVICES` (`0`: watches are free) |
| `X86SIM_MIN_FREE_MEM` | `3G` | A boot starts only while `MemAvailable` is at least this (`0`: off) |
| `X86SIM_MAX_LOAD` | `2x` | A boot starts only while the 1-minute load average is under this: `2x` = twice the CPU count, or a plain number (`0`: off) |
| `X86SIM_TOTAL_MEM_MAX` | none | Memory for all devices together: `MemoryMax` of `x86sim.slice`, the parent of every device's scope. Set again at each boot, so a change reaches the devices already running |
| `X86SIM_DEVICE_SWAP` | `auto` | May devices swap (`MemorySwapMax` of each scope and of the slice): `auto` = only when every active swap device is zram, `on`, `off` ([Many devices on one host](#many-devices-on-one-host)) |

Sizes are systemd's: `512M`, `5G`; a plain number is MB for `X86SIM_MIN_FREE_MEM`.

```sh
x86sim limits                       # the limits, what is in use, and whether a boot would start now
x86sim limits set X86SIM_MAX_DEVICES=3 X86SIM_MIN_FREE_MEM=5G X86SIM_MAX_LOAD=2x
x86sim limits set X86SIM_TOTAL_MEM_MAX=   # empty: back to the default
x86sim limits check [NAME]          # exit 3 and the reason when a boot would be refused now
```

## Per-device caps

Each device's scope (core `boot/container.rs`) takes its own values from the device's `launcher.json`; an empty one
falls back to the host-wide variable of the same name (`limits.env`, `x86sim.env`), then to the default. They apply at
the device's next start.

| Field (`launcher.json`) | Variable | Default | systemd property |
|---|---|---|---|
| `mem_max` | `X86SIM_MEM_MAX` | `12G` | `MemoryMax`; `infinity`: none. `MemorySwapMax` follows `X86SIM_DEVICE_SWAP` |
| `cpu_quota` | `X86SIM_CPU_QUOTA` | none | `CPUQuota`, e.g. `400%` = four cores |
| `cpu_weight` | `X86SIM_CPU_WEIGHT` | `40` | `CPUWeight` (desktop apps: 100) |
| `io_max` | `X86SIM_IO_MAX` | `400M` | `IOReadBandwidthMax` / `IOWriteBandwidthMax` (`0`: no scope at all) |
| (host-wide only) | `X86SIM_IO_BOOT_MAX` | `400M` on a host with no desktop session, else unset (off) | equal to the default `io_max` since #728, so it lifts only a lower one: the same caps while the phone boots, until its home screen (never less than `X86SIM_IO_MAX`), then `X86SIM_IO_MAX`. Headless (no graphical logind session of the user, no `DISPLAY` / `WAYLAND_DISPLAY`): on by default, as there is no desktop for the steady cap to keep responsive; set it empty to keep boots at `X86SIM_IO_MAX`. With a desktop: opt-in, as a boot can then take most of the disk for its seconds. One boot: `X86SIM_IO_BOOT_MAX=400M x86sim start PHONE`. See [Boot disk cap](#boot-disk-cap) |
| `io_iops` | `X86SIM_IO_IOPS` | `40000` | `IOReadIOPSMax` |
| (host-wide only) | `X86SIM_IO_TEST_MAX`, `X86SIM_IO_TEST_IOPS` | `400M`, `40000` | equal to the defaults since #728, so they lift only a lower cap: the caps while a UI test runs on the phone (see [UI tests](#ui-tests)); the phone's own cap when it is higher; empty: that cap stays |
| | `X86SIM_IO_DEV` | the device under the checkout (`df`) | The block device the two I/O limits name |

Set them with `x86sim limits device NAME cpu_quota=400% mem_max=6G` (empty value: the default), the MCP `sim_limits`
tool, or the device page's **Limits** fold in the web hub. A variable in the environment of the process that boots the
device wins over the device's setting.

The disk caps also apply to a running phone's page faults. While the host keeps its page cache, those are few; when
the host keeps evicting it (memory pressure from other work, or reclaim with free memory left, e.g. after
fragmentation), each app launch reads its code back from disk (1.5-3 GB for a cold Settings launch, ~0.7 GB for
SafariViewService's first page) at the cap. Until #728 the defaults were 40M / 4000, and those reads took 18 s to
minutes: SFSafariViewController's first page came after sdkcov's 12 s in 2 of 3 cold runs on a loaded host (the
phone's scope fully stalled on disk ~22% of the time, idle included); at 400M / 40000, in none of 4 (stall ~0%, peaks
of ~280 MB/s). Apple's simulator caps no disk. The trade-off of the higher default: less protection for the host's
disk, most of all when several phones start or launch apps at once on a host short of page cache. A lower `io_max`
keeps more of the disk for the desktop; the boot and UI test lifts below then raise it again where it matters.

### UI tests

An app a UI test launches (`XCUIApplication.launch()`, WebDriverAgent's sessions) has testmanagerd's 30 s, after which
the test gets "Timed out attempting to launch app" (XCTDaemonErrorDomain 5, [TESTING.md](TESTING.md), Appium and
WebDriverAgent). A cold launch at the caps then default (40M / 4000) took 19, 45 and 84 s and then hung; at `400M` / `40000` IOPS,
11-13 s. So while a UI test runs on a phone (`x86sim test`, also `--ui-test-runner` and the `xcodebuild` stand-in's
`test-without-building`, the MCP `xctest_run` tool, every shard and clone of a sharded run), its scope gets
`X86SIM_IO_TEST_MAX` and `X86SIM_IO_TEST_IOPS` (default `400M`, `40000`), each only where it is above the phone's
own cap, and then the phone's own caps again (core `boot::container::lift_io`; `x86sim test` says it in a line).
The other phones keep theirs. The caps go back when the last runner on the phone ends: a `flock` on the runner's
per-phone lock (`<device>/data/tmp/x86sim-xctest`, which jetsam also reads) waits for that, so a run that fails,
times out or is killed (also with SIGKILL) puts them back too, and a phone's next start begins at its own caps
anyway. An empty value keeps that cap during tests: `X86SIM_IO_TEST_MAX= X86SIM_IO_TEST_IOPS= x86sim test ...`.
Since #728 a phone's own default caps are 400M / 40000 too, so this lift only changes a phone whose cap was set lower.

Apple's simulator caps no disk, so this only narrows a difference x86Sim makes: the cap keeps a phone's page faults
off the desktop, and a UI test needs app launches within testmanagerd's limit more than the desktop needs the disk.

Check what a running device got: `systemctl --user show x86sim-<pid>.scope -p MemoryMax -p CPUQuotaPerSecUSec`
(the scope's name is in `systemctl --user list-units 'x86sim-*'`).

The GPU helper (mtlvk) that the devices on one GPU share runs in a scope of its own, `x86sim-mtlvk<gpu>-*.scope`
under `x86sim.slice`: its memory counts toward `X86SIM_TOTAL_MEM_MAX` but never toward one device's `mem_max`, so
one device reaching its cap cannot take Metal from the others (issue #307). Without a systemd user manager it runs
where the boot that started it runs.

The device's state dir keeps its scope's name (`var/run-a64-NAME/scope`) until x86Sim stops it. A device found off with
it still there died another way: when the user journal says the kernel's OOM killer killed processes in that scope,
`phones_list` (`oom`) and every tool that finds the device off say when, which process, and whether the host ran out of
memory or the scope reached its `mem_max` (core `oom.rs`; the answer is kept in `oom.txt` beside it).

Without a systemd user manager (no systemd, an ssh / container / `sudo -u` session) there is no scope: the per-device
caps and `X86SIM_TOTAL_MEM_MAX` are not applied (a warning says so); the host-wide boot checks still are.

### Boot disk cap

Measured with an iPhone 17 Pro, iOS 27.2 (NVMe; a host whose page cache stayed under 2.6 GB with 18 GB free, so a
boot re-read what reclaim took back), three boots each, interleaved; "cold": the phone's own files dropped from the
page cache first:

| Boot | steady cap (40M) | `X86SIM_IO_BOOT_MAX=400M` |
|------|------------------|---------------------------|
| cold | no home after 900 s, 3 of 3 (37-38 GB read) | 33.9, 23.7, 22.0 s (median 23.7; 3.1-4.7 GB read) |
| warm | 26.5 s, then no home after 900 s twice | 24.0, 24.1, 19.4 s (median 24.0) |

A second phone already running (its home screen swiped, 12 s windows, 9 each) kept its frame times while the other
booted: frame gap p50 / p90 16.9 / 25.1 ms idle, 16.7 / 24.7 ms during a capped boot, 16.7 / 25.0 ms during a 400M
boot. On a host with page cache to spare the gain is smaller (#592: a cold boot 88 s at 40M, 19 s uncapped).

## Many devices on one host

Three host settings let more devices fit. x86Sim never changes them on its own; all need root.

**Swap on zram.** Devices never swapped (`MemorySwapMax=0`): swap on a disk made a device that hit it crawl, every
touch waiting on page-ins. zram is swap in compressed RAM, and device memory compresses about 4:1 with zstd. Without
it the out-of-memory killer took devices while zram swap was still free; with zram at half of RAM, 10-12 devices fit
in 16 GB. So `X86SIM_DEVICE_SWAP=auto` (the default) lets devices swap only when every active swap device is zram. With
any disk swap active they don't, as before; `on` allows it anyway, `off` never. `x86sim limits` shows which applies
and why.

To add zram (Fedora and others ship it already; check `swapon --show`), with systemd's zram-generator:

```sh
sudo tee /etc/systemd/zram-generator.conf <<'CONF'
[zram0]
zram-size = ram / 2
compression-algorithm = zstd
swap-priority = 100
CONF
sudo systemctl daemon-reload && sudo systemctl start systemd-zram-setup@zram0.service
```

Some cloud images forbid swap to user services (`memory.swap.max=0` on `user.slice`, set again at every boot): there
devices cannot swap whatever this setting says, until that is lifted
(`sudo systemctl set-property user.slice MemorySwapMax=infinity`).

**KSM.** Devices share identical memory pages through KSM (`x86sim pool ksm on`, see [USAGE.md](USAGE.md#device-pool)).
ksmd scans 1000 pages every 20 ms while devices boot. Once they are up, little of their memory changes, and 100 pages a
scan keeps merging going for about a tenth of ksmd's CPU (not measured on x86Sim's own hosts yet). `pool up` slows it after the last boot
when it may write the setting, and otherwise says to run `x86sim pool ksm idle` (sudo); `pool ksm boot` sets 1000 again.
`X86SIM_KSM_IDLE_SCAN` changes the idle rate.

**inotify instances.** Every guest process that watches a file holds one: 70 per device during its boot, about 40 after
it (iPhone, iOS 27.2). Linux caps them for all of a user's processes together (`fs.inotify.max_user_instances`), at 128
unless the distribution raises it: not enough for two devices booting at once. Past the cap file watches in the devices
fail, and `fseventsd` exits each time it is started. `x86sim check` warns below four devices' worth. To raise it:

```sh
echo fs.inotify.max_user_instances=1024 | sudo tee /etc/sysctl.d/60-x86sim.conf && sudo sysctl --system
```

**Idle pool members.** A device at its home screen that nobody uses still takes about a tenth of a core (0.11 measured
on an iPhone 17 Pro, iOS 27.2, 2026-12-17): its timers and its services' polls. A pool freezes its free members (the
scope's cgroup freezer, as `x86sim pause`; no root): 0.000 cores while frozen, thawed by a take in
about 0.1 s ([USAGE.md](USAGE.md#device-pool), `pool up --freeze off` to keep them running). Time goes on while a
device is frozen: at the thaw its clock reads the real time, so timers that came due meanwhile fire at once and an
app sees the jump, as after a Mac's sleep. A frozen member still counts as running for the device limit;
a boot that waits for room may still have it stopped (it is thawed first).

**A paused device's memory.** A minute after a device was paused (a pool's free member, `x86sim pause`), its anonymous
and shared pages go to zram (cgroup v2 `memory.reclaim`, no root; core `pause.rs`): nothing touches them until it is
resumed, but in RAM they count against `X86SIM_MIN_FREE_MEM` and `pool up`'s reserve. Measured on an iPhone 18 Pro, iOS
27.2 (2026-12-26): 1441 MB anonymous + 131 MB shared to 0, at zram's 4.3:1 about 1.2 GB of RAM back; an idle device
that resumes takes about 0.5 GB of it into RAM again. The first screen read after the resume took 0.4-1.0 s
instead of 0.1-0.6 s (once 5.9 s, on a host at load 46). Only where devices may swap (`X86SIM_DEVICE_SWAP`) and all swap is zram, with
Linux 6.11 or newer, and while a tenth of the swap is free. A device resumed within the minute keeps its memory in RAM.

## At a limit

| Entry point | At a limit |
|---|---|
| web hub Start / Restart | refused; the reason shows as a message |
| MCP `sim_start` | refused with the reason; `wait_s` waits in the queue for up to that long |
| MCP `sim_restart`, `x86sim restart NAME`, `x86sim aot sim restart` | the device keeps its slot across the restart; refused only if it was not running and there is no room |
| `x86sim start NAME [--wait S]` | refused (exit 1, the reason), or waits in the queue for up to S seconds |
| `x86sim pool up N` | boots as many as fit and stops there, saying why (as for memory); `--wait S` waits up to S s per device in the queue for room instead (as `pool take --wait`). `--force` passes the pool's own memory reserve, never the host limits. Its reserve is the larger of 3 GB and `X86SIM_MIN_FREE_MEM` |
| `x86sim test` (clones), stand-in `xcodebuild` | go through the pool: fewer clones, the rest of the tests run on the device itself |
| `x86sim ctl boot` by hand | exit 3 with the reason; `X86SIM_LIMITS_WAIT=S` waits in the queue for up to S seconds |
| MCP `phone_take`, `x86sim pool take` | a free device of the pool, or with `wait_s` / `--wait` its queue (below) |

`X86SIM_LIMITS=0` in the environment turns the checks off for that boot (the only way past them).

Besides the settings above, a boot is refused while a running GPU helper (mtlvk, shared by the phones on one GPU)
has less than 5% of its sampler or texture indices free: every texture shaders reach and every distinct sampler
state of all its phones holds one, and a phone past them launches apps that abort. `x86sim limits` shows each
helper's use (`usage.gpu_helpers` in `--json`).

Whatever starts a boot, a device in the way is first stopped for it when its room may go to a waiter (a parked
device, a pool's free one: below), so a boot at the limit often still starts, a little later.

## Holders and the queue

When the host is full, who gets the next room is decided by a queue, and a device nobody needs right now is what
makes room. `tools/launcher/core/src/queue.rs`; its state is `queue.json` beside the claims, under the same lock.

**Holders.** A device can have a holder:

| Started or taken by | Holder | Lease renewed by |
|---|---|---|
| MCP `phone_take`, MCP `sim_start` (a device that was off) | the session (`mcp:<pid>`); ends with it | every tool call on the device |
| the hub's Start | the hub | its screen being watched |
| `x86sim pool take` | `--holder` (default `cli:$USER`), and `--pid` / `--hold-parent` | `x86sim pool renew` |
| a pool, for a free member | the pool | (always parked) |
| `x86sim start`, `x86sim ctl boot` from a terminal | none | |

A held device keeps its slot while it is off for a moment (a restart, a pool's erase), so nothing takes its place.

**Parked.** A holder that will not need its device for a while parks it: MCP `phone_park`, the hub's device menu
(**Park**), `x86sim limits park NAME`. A parked device stays up, as it was left, and is its holder's again at the next
use (`phone_park park=false`, **Take back**, `limits unpark`, or simply the next tool call on it). Only when someone
waits for room does it go: stopped for a boot that waits, or, a pool member, reset and handed to the take that waits.
Its former holder is told at its next call on it and takes one again. These count as parked too:

- a lease that ran out (30 min by default, `ttl_s`): the safeguard for a holder that forgot. A lease from
  `x86sim pool take` still ends with a reset, as before, since nothing renews it by use
- a holder process that is gone (a pool member of one is reset at once, as before)
- a pool's free member

Nothing else is ever taken: not a held device, however long unused, and not one started from a terminal. **Keep** (the
hub's device menu, `x86sim limits keep NAME [off]`) makes a held device exempt even when parked.

**The queue.** A boot that finds no room waits when asked to (`wait_s`, `--wait`, `X86SIM_LIMITS_WAIT`), and a boot
that comes later does not pass it, waiting or not ("N waiting ahead"). Room goes to the waiting in this order:

1. the group that holds the fewest devices
2. among groups that hold the same, the one that has waited longest
3. within a group, by priority (`high`, `normal`, `background`), then by arrival

A group is the processes that work together: `X86SIM_GROUP` (default: each MCP session, with its sub-agents, is its
own). The priority is a call's `priority` (MCP `sim_start`, `phone_take`; `x86sim pool take --priority`) or
`X86SIM_PRIORITY`. It orders a group among itself and never moves it ahead of another group. Nothing is stopped
for a `background` boot: it takes room that is free anyway.

The first in line gets the room of a device that may go: a pool's free member first, then the device parked the
longest. A device paired to go together with it (a phone's watch) needs its slot at the same time: both or neither.

**Pools** have the same queue for their members, beside the host's for device slots; a take passes both. The first
in line for a pool gets, in this order: a free booted member; a parked member (reset, then handed over); and, when it
waits, a member that is off, booted for it through the host's queue as the taker (which may stop a parked device or
another pool's free member; not with `x86sim pool take --booted-only`, MCP `booted_only`). A pool member stopped for someone's boot stays off until a take that waits needs it, or
`x86sim pool up`. A pool never grows by itself: a take that waits out its time with every member held fails
saying who holds them and, when the host has room, how to get one (`x86sim pool up N+1`, or a device of your own).

```sh
x86sim limits                    # ... and who holds what (held / parked / kept), and who waits, in order
x86sim limits park NAME          # unpark NAME; keep NAME [off]
x86sim limits front TICKET       # a waiter goes first (the ticket is in `x86sim limits`); cancel TICKET: it gives up
X86SIM_GROUP=release X86SIM_PRIORITY=high x86sim start qa --wait 600
```

The hub's Devices page shows a **Waiting** group while anyone waits (the owner: **First**, **Cancel**), and each
device's holder as a badge (Held, Parked, Kept).

## How the count works

`tools/launcher/core/src/limits.rs` is the one implementation: `x86sim limits` and `x86sim ctl boot` run it as
`x86sim ctl limits`, and the launcher, hub, MCP and pool call it directly.

- A device counts while its `darlingserver` runs (the one whose environment names `X86SIM_DEVICE`; AOT builders and
  other prefixes name no device), or while a boot that passed the check is still starting: a *claim* in
  `$XDG_RUNTIME_DIR/x86sim-limits/claims.json`, valid while the process that made it lives (and, for a claim with a
  TTL, until it runs out).
- Every check takes `flock` on `$XDG_RUNTIME_DIR/x86sim-limits/lock`, counts, decides and writes its claim before
  letting go. Two boots racing for the last slot take the lock in turn and the second sees the first's claim
  (`tests/cli/test_limits.py` races two processes for one slot). Older checkouts' Python limits tool uses the same
  lock and claims file, so boots from both honour each other's claims.
- The hub, MCP and CLI check (and claim, for 2 minutes) in their own process before they spawn `x86sim ctl boot`, so a
  refusal comes back at once; the boot checks again, finds that claim for its device and takes it over with its
  own pid. A device that already runs, or holds a claim, always passes (a restart).

- A device a holder keeps a slot for while it is off counts as well (above).

Read-only views: `x86sim limits [--json]` (with `held` and `waiting`), `x86sim check` (a **Limits** line, Warn while a boot would be refused),
MCP `sim_limits`, `phones_list` and `pool_status` (`limits`, and `room_for` counts the device limit too), the hub's pill.
