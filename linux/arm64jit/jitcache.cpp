// libarm64jit: persistent translation cache for the dyld shared cache's code.
//
// Two kinds of file in the cache dir, both keyed <uuid>-<build> (build: kCodegenVersion, code-shaping flags, the
// placement table's hash and the host CPU's features):
//   <key>.<exe>.bin  per process (warm start / AOT training), written on SIGUSR1 (memlog) or at exit with STATS.
//   <key>.aot        Stage 4 AOT image: the union of every .bin's blocks, translated by one builder process
//                    (X86SIM_A64_AOT_BUILD=1, at its exit). Every ASLR-off process (Speed 7; otherwise .app/
//                    executables, or X86SIM_A64_AOT_PROCS=name,name|all) loads it at start instead of its .bin.
//                    X86SIM_A64_AOT=0 disables.
// When the process runs with ADDR_NO_RANDOMIZE (setarch -R), the key also holds libarm64jit's load base: a file
// is used only when host addresses match too (otherwise the reloc table re-bases the emitted host addresses).
//
// Saves x86 blocks whose guest PC is in the sim shared-cache range to a file under
// X86SIM_A64_JITCACHE_DIR (default $X86SIM_SCRATCH/jitcache), keyed by the dyld cache UUID
// and a build id (bump when emit / StackLayout / fuse_svc / inline objc change). Blocks that
// emit HostCall (svc thunks, CNTPCT, …) are excluded — they bake ASLR-sensitive host pointers.
//
// Load restores the code slab after an identical prelude; emitter-recorded relocations fix
// absolute host Imm64s (objc counters, RSB patch sites, …). Relative jumps to terminal handlers
// stay valid when prelude_size matches. FastDispatch is cleared and refills on use.
#include "a64.h"
#include "live_profile.h"
#include <fcntl.h>
#include <sys/mman.h>
#include <algorithm>
#include <cstdio>
#include <cstring>
#include <cstdlib>
#include <memory>
#include <string>
#include <dirent.h>
#include <dlfcn.h>
#include <elf.h>
#include <link.h>
#include <set>
#include <sys/personality.h>
#include <sys/random.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include <pwd.h>
#include <signal.h>
#include <pthread.h>
#include <sys/syscall.h>
#include <sys/resource.h>
#include <atomic>
#include <mutex>
#include <vector>
#include <unordered_map>
#include <unordered_set>
#include <thread>

// What this library puts in a cache key (g_build and the chunk keys), for the tools that name images and chunks
// without running it: tools/launcher key.rs reads this symbol's value from the installed library and compares it with
// its own KEY_SCHEME (`x86sim-aot status`, `x86sim check`, the hub). 1: codegen, code-shaping flags, placement table;
// 2: also the host CPU's features (host_feature_hash); 3: and whether multiply-adds are unfused (its bit 63). Bump it
// with every change to what a key holds: a launcher that keys images one way and a translator that looks them up
// another never match, and nothing else says so (a translator installed before the host features went in left every
// phone without an image while the status said "current").
extern "C" __attribute__((visibility("default"), used)) const unsigned long long x86sim_a64_key_scheme = 3;

namespace a64 {

// <base>.tmp.<pid>.<random>: every phone has its own pid namespace, so the same program has the same pid in each (#843).
// Open it with O_EXCL.
std::string unique_tmp_path(const std::string &base) {
    u64 rnd = 0;
    if (getrandom(&rnd, sizeof rnd, 0) != (ssize_t)sizeof rnd) rnd = 0;
    char suf[48];
    snprintf(suf, sizeof suf, ".tmp.%d.%016llx", (int)getpid(), (unsigned long long)rnd);
    return base + suf;
}

namespace {

// Platforms 1: the window starts at 0x180000000, where tvOS and watchOS map their dyld cache (iOS's is at
// 0x1c0000000). With 0x1c0000000 a TV's or watch's whole system code fell outside it: never in the image, never in
// its .live feedback, so every process translated it privately (Carousel: 668K of 1.4M blocks, 84 MB of code plus
// ~100 MB of block metadata). The window is a filter and a layout hash only; nothing is sized by it.
constexpr u64 kCacheLo = 0x180000000ull;
// RAM 13: the persisted window ends at 0x300000000 (was 0x2c0000000): placed files also go above the cache window's
// old top, into the free 1 GB below the guest VM range (handlers.cpp / gheap.cpp start at 0x300000000).
constexpr u64 kCacheHi = 0x300000000ull;
// CODEGEN_VERSION: bump whenever translated code would change (emitter, IR passes, StackLayout, fuse_svc, inline objc,
// the cache format, reloc kinds). Speed 18: it replaces the libarm64jit build-id hash, so a rebuild that leaves codegen
// alone keeps every image chunk (tools/launcher x86sim-aot mirrors this value: core/src/key.rs).
// Loading still checks what can be checked: the prelude size and handler layout, reloc kinds, the image UUID.
// History (newest first):
//   0x1xxx: our own translator (github.com/SUKARDADDY/dynarmic). The low byte is the version above it was put on.
//   0x1357 memmove, bzero and memchr of guestlibc.cpp are ours; strcmp and strncmp look at the first byte before the rest
//   0x1157 a block's ways out while it is not linked lie in cold areas, entries are not aligned, an image block runs on into
//        the one behind it without a jump; A64JitState laid out anew (halt check, return table and dispatch mask are disp8)
//   0x1057 ten pinned guest registers (r8 - r11, rdi, rsi too), values computed in them; accesses folded to
//        [base + index * scale + offset]; constants reused; objc_msgSend's probe and the prelude's fallbacks changed
//   0x4e #846: the stub dylibs' setjmp family saves and restores the signal mask
//   0x4d #676: PAuth as an arm64 process on Apple silicon (keys off: RETAA / BRAA / LDRAA translate as their plain
//        forms, XPAC* strip to 47 bits, PACGA keyed); invalidating a range drops the cached blocks that run into it
//        (x86sim/dynarmic#7)
//   0x4c dynarmic merged upstream Darling's work: LSE atomics carry their location and may abort (the IR passes keep
//        what is around them), FRINT32/64 translate instead of raising, PAuth modes (opt-in)
//   0x4b #264: thunk number 0x80 is kept for a guest's own XNU syscall (svc #0x80): every later thunk's svc number,
//        so the stub dylibs' code, moved up by one (0x49 in its PR, before Translate 3's 0x4a)
//   0x4a Translate 3: [base + offset] loads / stores (folded address adds, shared fault fixups in the prelude), DMB
//        ISHLD / ISHST emit nothing and DMB ISH is lock or, 64-bit ADD / SUB / CMP take imm32 operands, CSEL / CSET on
//        the live host flags, CBZ / TBZ branch on the flag alone, 32-bit zero-extensions skipped when already zero
//        (0x49 is #264's raw svc)
//   0x57 the string functions of guestlibc.cpp take 16 bytes at a time
//   0x56 a register lost in UCVTF of an X register to an S one (#868), CLREX ends a reservation
//   0x55 Perf 24: a small dispatch table in front of the large one; pinned registers read and written in place; a block of an
//        image runs into the one laid out after it
//   0x54 Perf 23: guest calls and returns are host calls and returns; compares whose flags nothing reads leave them in the
//        host's flags; links are one jmp / jcc rel32; code that rarely runs has pages of its own; SP and x19 pinned, not
//        NZCV (0x4f - 0x53: unreleased experiments, not reused)
//   0x48 #216: SQRSHL / UQRSHL (scalar, vector) and scalar SQRSHRN / SQRSHRUN / UQRSHRN translated (they were
//        unimplemented-instruction exits)
//   0x47 Typing 1: indirect branches (br / blr, objc_msgSend's IMP) probe the fast dispatch table inline (own jump per
//        site); returns and probes of blocks that do not write FPCR use the entry FPCR (no FPCR load)
//   0x46 Load 1: shared link sites 16 / 15 bytes (PC stored by prelude entries), block entries 4-byte aligned,
//        one guard int3 (dynarmic: denser block code; 0x44 / 0x45: unreleased experiments, not reused)
//   0x43 RAM 14: an unlinked link site's no-halt path goes to the fast dispatch probe (image sites are no longer linked
//        to live-translated code)
//   0x42 register writes before a guest load / store are kept (a fault's handler sees the exact guest state)
//   0x41 a guest load whose value is unused is kept (it may fault: RyuJIT's null check ldr wzr, [xN])
//   0x40 Perf 22: every malloc_create_zone zone, malloc_size, kdebug, assert_owner, pthread_main_np as guest code
//   0x3c Perf 21: CheckBit terminals branch on the IsZero ZF
//   0x3b Perf 20: conditional branches on the live host flags after SetNZCV
//   0x3a Perf 19: r15 points 128 bytes into the JitState (disp8 guest registers)
//   0x38 Perf 18: QoS encode/decode, recursive unfair lock as guest code
//   0x37 Perf 17: zone API, malloc_default_zone, malloc_good_size fast paths
//   0x35 Perf 16: malloc/calloc/free fast paths as guest code (long ones in dead libmalloc functions)
//   0x33 Perf 15: strncmp, memchr, strchr, strnlen, os_unfair_lock fast paths as guest code
//   0x30 Perf 14: NZCV, x0, x8 pinned in r12-r14
//   0x2a Perf 9: forward block links skip the halt check
//   0x29 Perf 8: import stubs link to the libsystem stub dylibs, fixed in the cache window; their svc thunk blocks persisted
//   0x25 Perf 7: PopRSB hit path inline per return site
//   0x24 Perf 6: RSB 32 entries
//   0x23 Perf 5: spills to free callee-saved GPRs first
//   0x22 Perf 4: GetSetElimination forwards W<->X
//   0x21 Perf 1f: no objc_msgSend hit/miss counters
//   0x20 Perf 1c: image RSB push sites linked at load
//   0x1f Perf 1b: unlinked RSB entries go to the fast dispatch handler
//   0x1e Perf 1: dyld_sim's some_image_overridden count patched (dyldsim.cpp)
//   0x1d RAM 13: host calls through a fixed stub page (no reach limit)
//   0x1c LSE atomics/CAS/CASP drop a top-byte tag inline
//   0x1b RAM 3: unchecked fastmem (no inline address check, r13 allocatable)
//   0x1a Speed 35: inline FRINTA/FRINTX, FCVTAS/FCVTAU in image chunks
//   0x19 Speed 25: RSB push sites persisted unlinked
//   0x18 RSB on
//   0x17 Swift scan steps found per runtime
//   0x15 Speed 20: lock-free exclusive monitor
constexpr u64 kCodegenVersion = 0x00001357ull;
// kCodegenVersion (bits 0-15), code-shaping env flags (16-18), placement table hash (32-63) xor the host CPU's
// features (below). The load base is not part of it (relocations cover every base; a mapped image is keyed by its
// layout instead, see LoadPersistentCache).
u64 g_build = kCodegenVersion;
std::string g_key, g_aot_path;
// dynarmic's emitter picks instructions by the host CPU's features (AVX-512, AVX2, BMI2, GFNI, ...: Jit::HostFeatures,
// what every Jit's BlockOfCode reads). Code saved on one CPU and loaded on one without a feature it used dies of
// SIGILL: a cache built with AVX-512 and reused after the CPU lost it (another host, a VM moved or given a CPU template,
// a shared home directory) killed launchd_sim at once and the phone never booted. So the key holds them.
// Bit 63: multiply-adds are unfused (unfused_fma), so a host without FMA never loads code from before that, or from
// the other setting of X86SIM_A64_EXACT_FMA; a host with FMA keeps its key.
// FNV-1a (32-bit) over the feature mask's 8 bytes, little-endian (core/src/key.rs host_feature_hash mirrors it).
u32 host_feature_hash() {
    const u64 m = Dynarmic::A64::Jit::HostFeatures() | (u64)unfused_fma() << 63;
    u32 h = 2166136261u;
    for (int i = 0; i < 8; i++) h = (h ^ (uint8_t)(m >> (8 * i))) * 16777619u;
    return h;
}
bool g_aot_eligible = false;
bool g_aot_loaded = false;

uint8_t g_uuid[16]{};
bool g_uuid_ok = false;
std::string g_dir;
std::string g_path;
std::string g_cache_file;  // the main dyld cache file (Linux path)
std::weak_ptr<Dynarmic::A64::Jit::SharedCode> g_shared;

}  // namespace

// Simulator scratch dir: $X86SIM_SCRATCH, else <home>/scratch/x86sim. launchd jobs get no sim.env, so the home comes
// from the passwd entry of the real uid (HOME may be scrubbed or the guest's), then $HOME.
const std::string &scratch_dir() {
    static const std::string d = [] {
        if (const char *s = getenv("X86SIM_SCRATCH"); s && *s) return std::string(s);
        const char *home = nullptr;
        if (struct passwd *pw = getpwuid(getuid())) home = pw->pw_dir;
        if (!home || !*home) home = getenv("HOME");
        return std::string(home ? home : "") + "/scratch/x86sim";
    }();
    return d;
}

namespace {
std::string default_dir() {
    if (const char *d = getenv("X86SIM_A64_JITCACHE_DIR")) return d;
    return scratch_dir() + "/jitcache";
}
// X86SIM_A64_JITCACHE=0: no .bin / image load or save
bool jitcache_off() {
    static const bool off = getenv("X86SIM_A64_JITCACHE") && atoi(getenv("X86SIM_A64_JITCACHE")) == 0;
    return off;
}

// Speed 14: placement.txt lines "addr slot fsize mtime key" (hex addr/slot; key = path from RuntimeRoot/ on, or the
// app bundle path from Containers/ on). The table's hash is part of the key: another layout drops the image.
std::vector<Placement> g_place;  // sorted by key
std::string g_runtime_root;  // Linux path of RuntimeRoot/ (from the cache path)
std::vector<bool> g_place_used;
std::mutex g_place_mu;
// FNV-1a (64-bit) of a key from its last character to its first, so that placement_find has the hashes of all of a
// path's tails in one pass. ~830 files: with their paths as strings the table was 145 KB in every process.
struct TailHash {
    u64 h = 0xcbf29ce484222325ull;
    void add(char c) { h = (h ^ (uint8_t)c) * 0x100000001b3ull; }
};
// f(entry, key) for each line of the table that can be used; returns the hash of the whole file
template <typename F> u32 each_placement(const std::string &dir, F f) {
    if (const char *e = getenv("X86SIM_A64_PLACEMENT"); e && atoi(e) == 0) return 0;
    FILE *file = fopen((dir + "/placement.txt").c_str(), "r");
    if (!file) return 0;
    u32 h = 2166136261u, lines = 0;
    char line[4096];
    while (fgets(line, sizeof line, file)) {
        for (char *c = line; *c; c++) h = (h ^ (uint8_t)*c) * 16777619u;
        u64 addr, slot, fsize, mtime;
        int n = 0;
        if (sscanf(line, "%lx %lx %lu %lu %n", &addr, &slot, &fsize, &mtime, &n) != 4 || !n) continue;
        std::string_view key = line + n;
        while (!key.empty() && (key.back() == '\n' || key.back() == '\r')) key.remove_suffix(1);
        // inside the cache window's free top only (reserved PROT_NONE by host.cpp; nothing else maps there)
        if (addr < 0x2ac000000ull || addr + slot > kCacheHi || (addr & 0x3fff) || key.empty()) continue;
        TailHash t;
        for (size_t i = key.size(); i--;) t.add(key[i]);
        f(Placement{t.h, (u32)(addr >> 14), (u32)slot, fsize, (u32)mtime, lines++}, key);
    }
    fclose(file);
    return lines ? h : 0;
}
u32 placement_load(const std::string &dir) {
    g_place.reserve(1024);
    const u32 h = each_placement(dir, [](const Placement &p, std::string_view) { g_place.push_back(p); });
    std::sort(g_place.begin(), g_place.end(), [](const Placement &a, const Placement &b) { return a.key != b.key ? a.key < b.key : a.line < b.line; });
    g_place.shrink_to_fit();
    g_place_used.assign(g_place.size(), false);
    return h;
}

bool aot_eligible(const std::string &exe) {
    if (const char *a = getenv("X86SIM_A64_AOT"); a && atoi(a) == 0) return false;
    const char *b = strrchr(exe.c_str(), '/');
    std::string base = b ? b + 1 : exe;
    // Speed 28 (debug): X86SIM_A64_AOT_EXCLUDE=name,name keeps those processes off the image (bisecting)
    if (const char *x = getenv("X86SIM_A64_AOT_EXCLUDE"); x && (std::string(",") + x + ",").find("," + base + ",") != std::string::npos)
        return false;
    if (const char *l = getenv("X86SIM_A64_AOT_PROCS")) {
        std::string list = std::string(",") + l + ",";
        // Speed 7: "all" only where the image can be mapped shared (ASLR off: launchd_sim's children); elsewhere it
        // would be a private ~200 MB copy.
        if (list == ",all,") return (personality(0xffffffff) & ADDR_NO_RANDOMIZE) != 0;
        return list.find("," + base + ",") != std::string::npos;
    }
    // Speed 9: metalhostd is back on the image. Its Speed 8 NULL reads (MTLSimImplementation+0x218c/+0x1f6c) were not
    // the image: the logs show them in runs without it too. A command on a connection whose init found no
    // application context (NULL MTLSimApplicationContext*); host/metalhostd now cancels such connections.
    // Speed 9: not launchd_sim. Its libarm64jit lands elsewhere, so its prelude matches the image's only by chance
    // (near/far host calls); when it did, it built a layout of its own: a private 234 MB .map file, +60 MB PSS and
    // a 3 s slower start for the process every other one waits on.
    if (base == "launchd_sim") return false;
    // Speed 7: every process that can map the image shared (ASLR off: launchd_sim's children). With lazy metadata a
    // daemon pays ~1 MB for it and its shared-cache code becomes shared pages. Elsewhere: apps and backboardd.
    if (personality(0xffffffff) & ADDR_NO_RANDOMIZE) return true;
    return exe.find(".app/") != std::string::npos || (b && !strcmp(b + 1, "backboardd"));
}

}  // namespace

const Placement *placement_find(const char *path) {
    const Placement *best = nullptr;  // of several, the first in the file
    TailHash t;
    for (size_t i = strlen(path); i--;) {
        t.add(path[i]);
        if (i && path[i - 1] != '/') continue;
        const auto it = std::lower_bound(g_place.begin(), g_place.end(), t.h, [](const Placement &p, u64 key) { return p.key < key; });
        if (it != g_place.end() && it->key == t.h && (!best || it->line < best->line)) best = &*it;
    }
    return best;
}

bool placement_claim(const Placement *p, int fd) {
    struct stat st;
    if (fstat(fd, &st) || (u64)st.st_size != p->fsize || (u32)st.st_mtime != p->mtime) return false;
    std::lock_guard<std::mutex> l(g_place_mu);
    const size_t i = p - g_place.data();
    if (g_place_used[i]) return false;
    g_place_used[i] = true;
    return true;
}

void jitcache_prepare(const std::string &cache_path, const std::string &exe) {
    // Speed 7: FastDispatch table per process: 256K entries (4 MB) for apps and backboardd, whose hot sets need it;
    // 64K (1 MB) for daemons. X86SIM_A64_FD_ENTRIES=n overrides.
    {
        const char *b = strrchr(exe.c_str(), '/');
        size_t n = exe.find(".app/") != std::string::npos || (b && !strcmp(b + 1, "backboardd")) ? 0x40000 : 0x10000;
        if (const char *e = getenv("X86SIM_A64_FD_ENTRIES")) n = strtoul(e, nullptr, 0);
        Dynarmic::A64::Jit::SetFastDispatchEntries(n);
    }
    g_dir = default_dir();
    // cache_path is often a Darling path (/Volumes/SystemRoot/...); this ELF uses glibc fopen.
    std::string linux_path = cache_path;
    const char *prefix = "/Volumes/SystemRoot";
    if (linux_path.rfind(prefix, 0) == 0)
        linux_path = linux_path.substr(strlen(prefix));
    // Collapse accidental double slashes in the directory join from host.cpp.
    while (linux_path.find("//") != std::string::npos)
        linux_path.replace(linux_path.find("//"), 2, "/");
    if (size_t r = linux_path.find("/System/Library/Caches/com.apple.dyld/"); r != std::string::npos)
        g_runtime_root = linux_path.substr(0, r + 1);
    g_cache_file = linux_path;
    FILE *f = fopen(linux_path.c_str(), "rb");
    if (!f) {
        logf("jitcache: cannot open %s", linux_path.c_str());
        return;
    }
    // dyld_cache_header.uuid at 0x58 on this cache format.
    if (fseek(f, 0x58, SEEK_SET) != 0 || fread(g_uuid, 1, 16, f) != 16) {
        fclose(f);
        logf("jitcache: cannot read UUID");
        return;
    }
    fclose(f);
    g_uuid_ok = true;
    char hex[40];
    for (int i = 0; i < 16; i++) sprintf(hex + 2 * i, "%02x", g_uuid[i]);
    auto on = [](const char *e, bool dflt) { const char *v = getenv(e); return v ? atoi(v) == 1 : dflt; };
    g_build = kCodegenVersion | (u64)on("X86SIM_A64_FUSE_SVC", false) << 16 | (u64)on("X86SIM_A64_INLINE_OBJC", true) << 17 |
              (u64)timebase_apple() << 18 |
              (u64)strict_monitor() << 19 | (u64)memcheck() << 20 |  // CNTFRQ and the Swift deadline patch are in the code
              (u64)device_conf_key_bits() << 21;  // code-shaping settings from <device>/translator.conf (host.cpp)
    if (u32 ph = placement_load(g_dir)) {
        g_build |= (u64)ph << 32;
        if (getenv("X86SIM_A64_STATS")) logf("placement: %zu files, table %08x", g_place.size(), ph);
    }
    g_build ^= (u64)host_feature_hash() << 32;  // another CPU's code is another key (see host_feature_hash)
    char bh[24];
    snprintf(bh, sizeof bh, "%016llx", (unsigned long long)g_build);
    g_key = std::string(hex) + "-" + bh;
    const char *b = strrchr(exe.c_str(), '/');
    g_path = g_dir + "/" + g_key + "." + (b ? b + 1 : exe.c_str()) + ".bin";
    g_aot_path = g_dir + "/" + g_key + ".aot";
    g_aot_eligible = aot_eligible(exe);
    if (getenv("X86SIM_A64_STATS"))
        logf("jitcache: path %s", g_path.c_str());
}

u64 jitcache_image_code_bytes() {
    if (!g_uuid_ok || !g_aot_eligible || jitcache_off()) return 0;
    u64 code = 0;
    if (FILE *f = fopen(g_aot_path.c_str(), "rb")) {
        if (fseek(f, 32, SEEK_SET) || fread(&code, 8, 1, f) != 1) code = 0;  // PersistHeader::code_size
        fclose(f);
    }
    return code;
}

void jitcache_try_load(Dynarmic::A64::Jit::SharedCode &shared) {
    if (!g_uuid_ok) return;
    // Speed 28 (debug): X86SIM_A64_LIVE_ONLY=name,name: no image and no .bin (every block translated live)
    if (const char *x = getenv("X86SIM_A64_LIVE_ONLY")) {
        const size_t sl = g_path.rfind('/');
        const std::string f = g_path.substr(sl + 1);  // <key>.<exe>.bin
        for (std::string l = std::string(x) + ","; !l.empty();) {
            const std::string n = l.substr(0, l.find(','));
            l = l.substr(l.find(',') + 1);
            if (!n.empty() && f.size() > n.size() + 5 && f.compare(f.size() - n.size() - 5, n.size() + 5, "." + n + ".bin") == 0) {
                logf("jitcache: live only (X86SIM_A64_LIVE_ONLY)");
                g_uuid_ok = false;  // no save either
                return;
            }
        }
    }
    if (jitcache_off()) return;
    // Perf 8: blocks of the libsystem stub dylibs (fixed in the cache window) are in the image and the .bin files. The
    // first process of a key records the stubs' code hash; one whose stubs differ neither loads nor saves.
    {
        const std::string hp = g_dir + "/" + g_key + ".stubs";
        unsigned long long want = 0;
        FILE *f = fopen(hp.c_str(), "r");
        if (f && fscanf(f, "%llx", &want) != 1) want = 0;
        if (f) fclose(f);
        if (!want) {
            const std::string tmp = unique_tmp_path(hp);
            int wfd = open(tmp.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0644);
            if (wfd >= 0) {
                if (FILE *w = fdopen(wfd, "w")) {
                    fprintf(w, "%016llx\n", (unsigned long long)stub_code_hash());
                    fclose(w);
                } else {
                    close(wfd);
                }
            }
            if (link(tmp.c_str(), hp.c_str()) != 0 && (f = fopen(hp.c_str(), "r"))) { if (fscanf(f, "%llx", &want) != 1) want = 0; fclose(f); }
            unlink(tmp.c_str());
        }
        if (want && want != stub_code_hash()) {
            logf("jitcache: stub dylib code %016llx is not this key's %016llx: no image or .bin", (unsigned long long)stub_code_hash(), want);
            g_uuid_ok = false;
            return;
        }
    }
    struct stat st;
    const std::string &path = g_aot_eligible && stat(g_aot_path.c_str(), &st) == 0 ? g_aot_path : g_path;
    if (stat(path.c_str(), &st) != 0) return;
    timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    // Speed 6: the AOT image's code is mapped from a relocated copy shared by every process with the same layout
    // (X86SIM_A64_AOT_SHARE=0: private copy as before).
    const bool share = &path == &g_aot_path && !(getenv("X86SIM_A64_AOT_SHARE") && atoi(getenv("X86SIM_A64_AOT_SHARE")) == 0);
    size_t n = Dynarmic::A64::Jit::LoadPersistentCache(shared, path, g_uuid, g_build, kCacheLo, kCacheHi, share);
    clock_gettime(CLOCK_MONOTONIC, &t1);
    g_aot_loaded = n && &path == &g_aot_path;
    if (n)
        logf("jitcache: loaded %zu blocks from %s (%.1f MB, %.0f ms)", n, path.c_str(), st.st_size / 1048576.0,
             (t1.tv_sec - t0.tv_sec) * 1e3 + (t1.tv_nsec - t0.tv_nsec) / 1e6);
    else
        logf("jitcache: load miss or mismatch for %s", path.c_str());
}

void jitcache_try_save(Dynarmic::A64::Jit::SharedCode &shared, const std::string &to) {
    if (!g_uuid_ok) return;
    const std::string &dst = to.empty() ? g_path : to;
    if (jitcache_off()) return;
    mkdir(g_dir.c_str(), 0755);
    const std::string tmp = unique_tmp_path(dst);
    size_t bytes = Dynarmic::A64::Jit::SavePersistentCache(shared, tmp, g_uuid, g_build, kCacheLo, kCacheHi);
    if (!bytes) {
        unlink(tmp.c_str());
        if (getenv("X86SIM_A64_STATS")) logf("jitcache: nothing to save");
        return;
    }
    if (rename(tmp.c_str(), dst.c_str()) != 0) {
        logf("jitcache: rename failed");
        unlink(tmp.c_str());
        return;
    }
    logf("jitcache: saved %.1f MB to %s", bytes / 1048576.0, dst.c_str());
}

// Speed 5: the cache used to be written only on SIGUSR1 or at exit with X86SIM_A64_STATS, so normal use never warmed
// it. Now a low-priority thread saves this process's .bin once translation has been quiet (<500 new blocks per 10 s)
// for ~20 s, or every 120 s while it keeps growing, when it grew by a quarter since its last save (at least
// kMinNewBlocks blocks; see save_if_grown), and __exit saves once kMinNewBlocks were added since the last save/load
// (jitcache_save_on_exit). The snapshot holds the shared lock only for the copy (no unlink; see SavePersistentCache).
// X86SIM_A64_JITCACHE_AUTOSAVE=0 turns both off.
constexpr u64 kMinNewBlocks = 5000;
std::atomic<u64> g_saved_blocks{0};

// Speed 9: not in a process that loaded the AOT image (X86SIM_A64_AOT_AUTOSAVE=1 to keep it, for training .bins). Its
// .bin is never read back while the image exists, yet every such process wrote one of ~240 MB (the image's blocks
// registered so far): ~6.5 GB per boot.
// Speed 31: training feedback from processes on the AOT image. Their .bin is never written (above), so blocks the image
// lacks (untrained paths of cache libraries, placed app code) were translated live on every start, forever. With
// X86SIM_A64_AOT_LIVE=1 (opt-in; Speed 32: as a default it grew the image past the slab) such a process keeps <key>.<exe>.live: the union of the descriptors it translated itself
// (header like an A64JC06 file, descriptor count at +40, 24-byte entries from +160, no code). tools/launcher's hot set
// reads them like training .bins, so `x86sim-aot update` moves those blocks into their library's chunk.
static bool live_env() {
    // Speed 33: default on (=0 off) now that feedback rebuilds stay in their slots (x86sim-aot)
    static const bool on = [] { const char *e = getenv("X86SIM_A64_AOT_LIVE"); return !e || atoi(e) != 0; }();
    return on;
}
static bool live_on() {
    return live_env() && g_aot_loaded && g_uuid_ok && !getenv("X86SIM_A64_AOT_BUILD");
}
std::atomic<u64> g_live_saved{0};
// RAM 2 (JIT): the .live file was the union of every session's live translations, forever (SpringBoard.live: 1.2M
// descriptors; the training set grew ~400 MB a day, so each full build left more out). Now it is what this program
// used in its last kLiveKeep sessions: its live translations and the image blocks it ran (both are training, the
// image blocks keep their place), each entry with the number of sessions since it was last used. Entries: u64
// descriptor, u32 flags (bit 0: translated live at some point), u32 age; header byte 48 = 2 ("A64JC06" files of
// format 1 have zeros there and only live translations: read with flags 1, age 0). Several processes of one program
// (WebContent) share the file: the last writer's view wins.
constexpr u32 kLiveKeep = 8;
static std::mutex g_live_mu;
static bool live_due(u64 n) { return live_on() && n >= g_live_saved.load() + 500; }
static bool g_live_aged;  // the history was read in this session
static void save_live(Dynarmic::A64::Jit::SharedCode &sc, const char *why) {
    const u64 n = Dynarmic::A64::Jit::GetSharedStats(sc).blocks;
    if (!live_due(n)) return;
    std::lock_guard lk(g_live_mu);
    if (!live_due(n)) return;  // another saver finished while we waited
    std::string path = g_path.substr(0, g_path.size() - 4) + ".live";
    // The history is read anew for each save and not kept: in memory it was 16 bytes per block, 22 MB on an idle phone,
    // for a handful of saves. What this process used comes from its own lists each time, and the file is the last save's.
    live::Profile history;
    if (FILE *f = fopen(path.c_str(), "rb")) {
        uint8_t h[160];
        u64 m = 0;
        if (fread(h, 1, 160, f) == 160 && !memcmp(h, "A64JC06", 8) && (memcpy(&m, h + 40, 8), m < (1u << 26))) {
            history = live::read(f, m, h[48] == 2, kLiveKeep, !g_live_aged);
        }
        fclose(f);
    }
    auto translated = Dynarmic::A64::Jit::GetDynamicDescriptors(sc, kCacheLo, kCacheHi);
    auto used = Dynarmic::A64::Jit::GetUsedImageDescriptors(sc, kCacheLo, kCacheHi);
    live::merge(history, std::move(translated), std::move(used));
    const std::string tmp = unique_tmp_path(path);
    int wfd = open(tmp.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0644);
    if (wfd < 0) return;
    FILE *f = fdopen(wfd, "wb");
    if (!f) { close(wfd); unlink(tmp.c_str()); return; }
    uint8_t h[160]{};
    memcpy(h, "A64JC06", 8);
    memcpy(h + 8, g_uuid, 16);
    memcpy(h + 24, &g_build, 8);
    const u64 cnt = history.size();
    memcpy(h + 40, &cnt, 8);
    h[48] = 2;
    size_t live_n = 0, cur = 0;
    const bool ok = fwrite(h, 1, sizeof h, f) == sizeof h && live::write(f, history, live_n, cur);
    const bool flushed = fflush(f) == 0;
    const bool closed = fclose(f) == 0;
    if (ok && flushed && closed && rename(tmp.c_str(), path.c_str()) == 0) {
        g_live_saved = n, g_live_aged = true;
        Dynarmic::A64::Jit::ForgetUsedImageBlocks(sc);  // the file has them: the next save starts from it
        logf("jitcache: %s live save: %zu descriptors (%zu used this session, %zu ever translated live) to %s", why, history.size(), cur, live_n, path.c_str());
    } else {
        unlink(tmp.c_str());
    }
}

static bool autosave_on() {
    const char *e = getenv("X86SIM_A64_JITCACHE_AUTOSAVE");
    const char *a = getenv("X86SIM_A64_AOT_AUTOSAVE");
    if (g_aot_loaded && !(a && atoi(a) == 1)) return false;
    return !(e && atoi(e) == 0) && !jitcache_off() && !getenv("X86SIM_A64_AOT_BUILD");
}
// #592: a save writes the whole cache (code too). In a boot without an AOT image every busy process grew without pause
// and rewrote its file every 120 s at the scope's 40 MB/s write cap (16.7 GB in one iOS 26.0 first boot), competing
// with the boot's own page reads. During the session a save now waits for a quarter more blocks than the last one held
// (at least kMinNewBlocks), so what a process writes stays within a few times its final file; the exit save keeps the
// plain threshold, so nothing translated is lost.
static bool save_due(u64 n, bool exiting) {
    const u64 saved = g_saved_blocks.load();
    return autosave_on() && n >= saved + (exiting ? kMinNewBlocks : std::max(kMinNewBlocks, saved / 4));  // (the image is loaded after the saver starts)
}
static void save_if_grown(Dynarmic::A64::Jit::SharedCode &sc, const char *why, bool exiting = false) {
    const u64 n = Dynarmic::A64::Jit::GetSharedStats(sc).blocks;
    if (!save_due(n, exiting)) return;
    timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    jitcache_try_save(sc);
    clock_gettime(CLOCK_MONOTONIC, &t1);
    g_saved_blocks = n;
    logf("jitcache: %s save at %llu blocks (%.0f ms)", why, (unsigned long long)n,
         (t1.tv_sec - t0.tv_sec) * 1e3 + (t1.tv_nsec - t0.tv_nsec) / 1e6);
}

// x86Sim (2026-11-13): the shared translation lock across a fork() (malloc.cpp's fork hooks): a child forked while
// another thread translated (Jit::Impl::GetBlock) waited for the lock forever at its first new block.
static std::shared_ptr<Dynarmic::A64::Jit::SharedCode> g_fork_shared;
void jit_fork_lock() {
    g_fork_shared = g_shared.lock();
    if (g_fork_shared) Dynarmic::A64::Jit::LockShared(*g_fork_shared);
}
void jit_fork_unlock() {
    if (g_fork_shared) Dynarmic::A64::Jit::UnlockShared(*g_fork_shared);
    g_fork_shared.reset();
}

void jitcache_set_shared(const std::shared_ptr<Dynarmic::A64::Jit::SharedCode> &sp) {
    g_shared = sp;
    g_saved_blocks = Dynarmic::A64::Jit::GetSharedStats(*sp).blocks;  // what the load brought in
    if (!g_uuid_ok || (!autosave_on() && !live_env())) return;
    {
        // Busy processes (SpringBoard, backboardd, Preferences) never stop translating entirely: "quiet" is under
        // 500 new blocks per 10 s, and a save is forced every 120 s while the hot set keeps growing.
        helper_job(10e3, [last = (u64)0, quiet = 0, since = 0]() mutable {
            auto sp = g_shared.lock();
            if (!sp) return -1.0;
            const u64 n = Dynarmic::A64::Jit::GetSharedStats(*sp).blocks;
            quiet = n - last < 500 ? quiet + 1 : 0;
            last = n;
            since++;
            if ((quiet >= 2 || since >= 12) && (save_due(n, false) || live_due(n))) helper_low([&] {
                // With an AOT image we normally save only the live profile. Its own
                // counter advances even when full-cache autosaves are disabled.
                const u64 before = g_saved_blocks.load(), live_before = g_live_saved.load();
                save_if_grown(*sp, quiet >= 2 ? "idle" : "periodic");
                save_live(*sp, quiet >= 2 ? "idle" : "periodic");
                if (g_live_saved.load() != live_before) heap_trim();
                if (g_saved_blocks.load() != before || g_live_saved.load() != live_before) since = 0;
            });
            return 10e3;
        });
    }
}

void jitcache_save_on_exit() {
    if (auto sp = g_shared.lock()) save_live(*sp, "exit");
    if (!autosave_on()) return;
    if (auto sp = g_shared.lock()) save_if_grown(*sp, "exit", true);
}

// X86SIM_A64_AOT_BUILD=1, at the builder's exit: translate the union of every training .bin's blocks (same key)
// on this thread and save them as the AOT image. Stops short of the code cache's end (a full cache is cleared).
// The AOT builder translates blocks of placed files too: map each file's segments (read-only; code needs no fixups)
// at its slot, as dyld_sim would in a sim process. Returns the number mapped.
int placement_map_all() {
    int n = 0;
    each_placement(g_dir, [&](const Placement &p, std::string_view key) {
        // Speed 31: app keys ("Containers/...") resolve under the device's data dir (tools/launcher passes it as
        // X86SIM_A64_AOT_DEVICE_DATA); before, the app tier's files were never mapped and their chunks faulted.
        static const char *dev_data = getenv("X86SIM_A64_AOT_DEVICE_DATA");
        const bool app = key.starts_with("Containers/");
        if (app ? !dev_data : g_runtime_root.empty()) return;
        const std::string path = (app ? std::string(dev_data) + "/" : g_runtime_root) + std::string(key);
        const bool is_dyld = key == "usr/lib/dyld_sim";
        int fd = open(path.c_str(), O_RDONLY);
        if (fd < 0) return;
        struct stat st;
        uint8_t hdr[0x10000];
        u64 slice = 0;
        ssize_t got = fstat(fd, &st) == 0 && (u64)st.st_size == p.fsize ? pread(fd, hdr, sizeof hdr, 0) : -1;
        if (got >= 8 && !memcmp(hdr, "\xca\xfe\xba\xbe", 4)) {  // fat: the arm64 slice
            const uint32_t nf = __builtin_bswap32(*(const uint32_t *)(hdr + 4));
            for (uint32_t i = 0; i < nf && 8 + 20 * (i + 1) <= (uint32_t)got; i++)
                if (__builtin_bswap32(*(const u32 *)(hdr + 8 + 20 * i)) == 0x0100000Cu) slice = __builtin_bswap32(*(const u32 *)(hdr + 16 + 20 * i));
            got = slice ? pread(fd, hdr, sizeof hdr, slice) : -1;
        }
        if (got < 32 || *(const u32 *)hdr != 0xfeedfacfu) { close(fd); return; }
        const u32 ncmds = *(const u32 *)(hdr + 16);
        u64 lo = ~0ull;
        for (int pass = 0; pass < 2; pass++) {
            u32 off = 32;
            for (u32 i = 0; i < ncmds && off + 72 <= (u32)got; i++) {
                const u32 cmd = *(const u32 *)(hdr + off), cs = *(const u32 *)(hdr + off + 4);
                if (cmd == 0x19) {
                    u64 vm, vs, fo, fs; memcpy(&vm, hdr + off + 24, 8); memcpy(&vs, hdr + off + 32, 8);
                    memcpy(&fo, hdr + off + 40, 8); memcpy(&fs, hdr + off + 48, 8);
                    const int ip = *(const int *)(hdr + off + 60);
                    if (!(ip == 0 && fs == 0)) {
                        if (pass == 0) lo = std::min(lo, vm);
                        else if (fs) mmap((void *)(p.addr() + vm - lo), fs, PROT_READ | (is_dyld ? PROT_WRITE : 0), MAP_PRIVATE | MAP_FIXED, fd, slice + fo);
                    }
                }
                if (!cs) break;
                off += cs;
            }
        }
        close(fd);
        // dyld_sim runs patched (dyld_sim_patches, as host.cpp applies it at load): translate the same code
        if (is_dyld && lo != ~0ull) dyld_sim_patches(p.addr() - lo);
        n++;
    });
    return n;
}

// Speed 18: the chunked AOT image (tools/launcher, x86sim-aot). X86SIM_A64_AOT_JOB=<job file>: this builder translates
// the listed chunks, one library / executable each, every one into its own slot of the slab, and saves each as a chunk
// file (A64CK01). x86sim-aot assembles the chunks into the <key>.aot image (its own assembler).
// Job file lines:
//   progress <file>                 JSON lines appended per chunk (and every ~100K blocks)
//   pool <file>                     union the constant pool of an existing chunk (every chunk kept in the image)
//   region <bytes>                  new constants go from this pool offset on (disjoint per parallel builder)
//   chunk <name> <slot_off> <slot_size> <out> <entries>
// Entries file (u64 LE): n_ranges, n_ranges x (lo, hi), n_hot, hot descriptors (in the order to lie in: hot.rs placed), n_static,
// static PCs. Hot blocks are emitted first (contiguous at the slot start); then the static entries and every direct successor
// inside the ranges, breadth first. A block is only ever entered at its exact guest PC, so a guess that lands in
// data is translated but never runs: the guest must branch to that PC, i.e. it is code (immutable cache pages; a
// written page invalidates as before).
static void aot_job(GuestThread &t, Dynarmic::A64::Jit::SharedCode &sc, const char *job) {
    FILE *jf = fopen(job, "r");
    if (!jf) { logf("aot job: cannot open %s", job); return; }
    FILE *prog = nullptr;
    std::vector<uint8_t> pool;
    size_t region = 0;
    struct Chunk { std::string name, out, entries; u64 off, size; };
    std::vector<Chunk> chunks;
    char line[8192];
    while (fgets(line, sizeof line, jf)) {
        char a[4096], b[4096], c[4096];
        unsigned long long x, y;
        if (sscanf(line, "progress %4095s", a) == 1) prog = fopen(a, "a");
        else if (sscanf(line, "pool %4095s", a) == 1) {
            auto p = Dynarmic::A64::Jit::ReadPersistentPool(a);
            if (p.size() > pool.size()) pool.resize(p.size(), 0);
            for (size_t i = 0; i < p.size(); i++) if (p[i]) pool[i] = p[i];
        } else if (sscanf(line, "region %llu", &x) == 1) region = x;
        else if (sscanf(line, "chunk %4095s %llu %llu %4095s %4095s", a, &x, &y, b, c) == 5) chunks.push_back({a, b, c, x, y});
    }
    fclose(jf);
    auto emit = [&](const char *fmt, auto... args) {
        if (!prog) return;
        fprintf(prog, fmt, args...);
        fputc('\n', prog);
        fflush(prog);
    };
    if (!pool.empty() || region) Dynarmic::A64::Jit::SetConstantPoolRegion(sc, pool, std::max(region, pool.size()));
    if (!g_place.empty()) logf("aot job: mapped %d of %zu placed files", placement_map_all(), g_place.size());
    const u64 cap = Dynarmic::A64::Jit::CodeCapacity(sc);
    timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    emit("{\"event\":\"start\",\"chunks\":%zu,\"pid\":%d,\"codegen\":%llu}", chunks.size(), getpid(), (unsigned long long)kCodegenVersion);
    for (size_t ci = 0; ci < chunks.size(); ci++) {
        const Chunk &ch = chunks[ci];
        timespec c0, c1;
        clock_gettime(CLOCK_MONOTONIC, &c0);
        std::vector<u64> ranges, hot, stat;
        if (FILE *ef = fopen(ch.entries.c_str(), "rb")) {
            auto rd = [&](std::vector<u64> &v, u64 mul) {
                u64 n = 0;
                if (fread(&n, 8, 1, ef) != 1 || n > (1ull << 28)) return false;
                v.resize(n * mul);
                return fread(v.data(), 8, v.size(), ef) == v.size();
            };
            const bool ok = rd(ranges, 2) && rd(hot, 1) && rd(stat, 1);
            fclose(ef);
            if (!ok) { emit("{\"event\":\"chunk\",\"name\":\"%s\",\"i\":%zu,\"state\":\"error\",\"why\":\"entries\"}", ch.name.c_str(), ci); continue; }
        }
        if (ch.off + ch.size > cap) { emit("{\"event\":\"chunk\",\"name\":\"%s\",\"i\":%zu,\"state\":\"error\",\"why\":\"slot beyond slab\"}", ch.name.c_str(), ci); continue; }
        auto in_range = [&](u64 pc) {
            if (pc & 3) return false;
            for (size_t i = 0; i < ranges.size(); i += 2) if (pc >= ranges[i] && pc + 4 <= ranges[i + 1]) return true;
            return false;
        };
        Dynarmic::A64::Jit::BeginChunk(sc, ch.off);
        std::set<u64> seen;
        std::vector<u64> work, succ;
        u64 blocks = 0, tick = 0;
        bool overflow = false;
        // Stop this far before the slot end: the check runs before each PretranslateCollect, which can emit tens of KB
        // (a block and its far code). size/8 alone left 16 KB in a 128 KB slot ("all" scope) and the code ran past it.
        const u64 margin = std::min<u64>(std::max<u64>(ch.size / 8, 64 << 10), std::min<u64>(ch.size / 2, 256 << 10));
        const u64 limit = ch.off + ch.size - margin;
        // to: where the successors go (nullptr: not followed). following: the block translated next, if known
        auto one = [&](u64 d, std::vector<u64> *to, u64 following = 0) {
            if (!in_range(d & ((1ull << 56) - 1)) || !seen.insert(d).second) return;
            if (Dynarmic::A64::Jit::ChunkCodeEnd(sc) > limit) { overflow = true; return; }
            succ.clear();
            if (t.jit->PretranslateCollect(d, succ, following)) blocks++;
            if (to) for (u64 s : succ) if (!seen.count(s)) to->push_back(s);
            if (blocks - tick >= 100000) {
                tick = blocks;
                emit("{\"event\":\"progress\",\"name\":\"%s\",\"i\":%zu,\"blocks\":%llu,\"used\":%llu}", ch.name.c_str(), ci,
                     (unsigned long long)blocks, (unsigned long long)(Dynarmic::A64::Jit::ChunkCodeEnd(sc) - ch.off));
            }
        };
        // hot blocks first (contiguous at the slot start), then their successors and the static entries, depth first
        // from each entry (a function's blocks stay together)
        // without static entries (scope "hot": the trained blocks only) nothing is followed
        std::vector<u64> next;
        for (size_t i = 0; i < hot.size() && !overflow; i++) one(hot[i], stat.empty() ? nullptr : &next, i + 1 < hot.size() ? hot[i + 1] : 0);
        const u64 hot_used = Dynarmic::A64::Jit::ChunkCodeEnd(sc) - ch.off, hot_blocks = blocks;
        work.assign(next.rbegin(), next.rend());
        for (size_t i = 0; !overflow; i++) {
            while (!work.empty() && !overflow) {
                const u64 d = work.back();
                work.pop_back();
                one(d, &work, Dynarmic::A64::Jit::kNextPc);  // (it is the last one put there)
            }
            if (i >= stat.size()) break;
            work.push_back(stat[i]);
        }
        const u64 used = Dynarmic::A64::Jit::ChunkCodeEnd(sc) - ch.off;
        const std::string tmp = unique_tmp_path(ch.out);
        // Never save code that ran past the slot: it would overlap the next chunk in the image (assembly refuses it).
        const bool past_slot = used > ch.size;
        if (past_slot) logf("aot: %s: code ran %llu bytes past its %llu-byte slot; not saved", ch.name.c_str(),
                            (unsigned long long)(used - ch.size), (unsigned long long)ch.size);
        size_t bytes = blocks && !past_slot ? Dynarmic::A64::Jit::SaveChunk(sc, tmp, g_uuid, g_build, kCacheLo, kCacheHi, ch.off) : 0;
        if (!bytes) { unlink(tmp.c_str()); }
        else if (rename(tmp.c_str(), ch.out.c_str()) != 0) { unlink(tmp.c_str()); bytes = 0; }
        Dynarmic::A64::Jit::DiscardCode(sc, ch.off, ch.off + used);
        clock_gettime(CLOCK_MONOTONIC, &c1);
        emit("{\"event\":\"chunk\",\"name\":\"%s\",\"i\":%zu,\"state\":\"%s\",\"blocks\":%llu,\"used\":%llu,\"bytes\":%zu,\"overflow\":%s,\"secs\":%.2f,\"pool\":%zu,\"hot_used\":%llu,\"hot_blocks\":%llu}",
             ch.name.c_str(), ci, bytes ? "done" : (blocks ? "error" : "empty"), (unsigned long long)blocks, (unsigned long long)used, bytes,
             overflow ? "true" : "false", (c1.tv_sec - c0.tv_sec) + (c1.tv_nsec - c0.tv_nsec) / 1e9, Dynarmic::A64::Jit::ConstantPoolUsed(sc),
             (unsigned long long)hot_used, (unsigned long long)hot_blocks);
    }
    clock_gettime(CLOCK_MONOTONIC, &t1);
    emit("{\"event\":\"end\",\"secs\":%.2f}", (t1.tv_sec - t0.tv_sec) + (t1.tv_nsec - t0.tv_nsec) / 1e9);
    if (prog) fclose(prog);
}

void jitcache_aot_build(GuestThread &t) {
    auto sp = g_shared.lock();
    if (!g_uuid_ok || !sp) { logf("aot: no shared code / cache key"); return; }
    if (const char *job = getenv("X86SIM_A64_AOT_JOB")) { aot_job(t, *sp, job); return; }
    timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    std::set<u64> descs;
    int files = 0;
    if (DIR *d = opendir(g_dir.c_str())) {
        // Any build's training files for this image: the hot set (block PCs) outlives codegen changes.
        const std::string pre = g_key.substr(0, 32) + "-";
        while (dirent *e = readdir(d)) {
            std::string n = e->d_name;
            if (n.rfind(pre, 0) != 0 || n.size() < 4 || n.compare(n.size() - 4, 4, ".bin") != 0) continue;
            auto v = Dynarmic::A64::Jit::ReadPersistentDescriptors(g_dir + "/" + n, g_uuid, 0);
            logf("aot: %s: %zu blocks", n.c_str(), v.size());
            descs.insert(v.begin(), v.end());
            files++;
        }
        closedir(d);
    }
    const u64 limit = (u64)(getenv("X86SIM_A64_CODECACHE_MB") ? atoi(getenv("X86SIM_A64_CODECACHE_MB")) : 256) * 7 / 8 << 20;
    if (!g_place.empty()) logf("aot: mapped %d of %zu placed files", placement_map_all(), g_place.size());
    size_t done = 0;
    for (u64 ld : descs) {
        if (Dynarmic::A64::Jit::GetSharedStats(*sp).code_bytes > limit) { logf("aot: code cache limit reached"); break; }
        t.jit->Pretranslate(ld);
        done++;
    }
    clock_gettime(CLOCK_MONOTONIC, &t1);
    logf("aot: %d files, %zu unique blocks, translated %zu in %.1f s", files, descs.size(), done,
         (t1.tv_sec - t0.tv_sec) + (t1.tv_nsec - t0.tv_nsec) / 1e9);
    jitcache_try_save(*sp, g_aot_path);
}

void jitcache_save_if_shared() {
    // RAM 2 (JIT): SIGUSR1 (memlog) in a process on the AOT image wrote a whole-slab .bin (1.2-1.3 GB: every image
    // block it had registered) over its training profile; it saves only its .live there, like the autosave thread.
    if (g_aot_loaded && !autosave_on()) {
        if (auto sp = g_shared.lock()) save_live(*sp, "memlog");
        return;
    }
    if (auto sp = g_shared.lock()) {
        jitcache_try_save(*sp);
        g_saved_blocks = Dynarmic::A64::Jit::GetSharedStats(*sp).blocks;
    }
}

const std::string &jitcache_cache_file() { return g_cache_file; }
std::string jitcache_path() { return g_path; }

}  // namespace a64
