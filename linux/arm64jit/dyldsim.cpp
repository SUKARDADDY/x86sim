// Speed 6: native shortcuts inside dyld_sim (iOS 27.x), applied after dyld_sim is mapped, before it runs.
//
// JustInTimeLoader::matchesPath(state, path) is how dyld finds an already-loaded image for dlopen and friends: for
// each of the ~900 loaded images it compares the path, then (dylibs) the install name. To get the install name it
// builds a full mach_o::Image (Loader::image -> Image::makeFromDyldMapped, which walks every segment and the
// linkedit) and calls Header::installName (another load-command walk through blocks). Under the JIT that was ~54% of
// SpringBoard's dyld_sim prepare (~19 s). The two calls are replaced by one call to a short arm64 routine that reads
// LC_ID_DYLIB from the loader's mach header; the rest of matchesPath (strlen/memcmp, PseudoDylib) is Apple's code.
// X86SIM_A64_DYLD_NATIVE=0 leaves dyld_sim alone.
#include "a64.h"
#include <algorithm>
#include "macho.h"
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <optional>
#include <string>
#include <sys/uio.h>
#include <unistd.h>
#include <unordered_map>
#include <vector>

// Bump with every change to what dyld_sim_patches() writes or dyld_scan_read_code() answers: the launcher keys the AOT
// image's dyld_sim chunk by it (tools/launcher key.rs, discover.rs), so an update translates that chunk again.
extern "C" __attribute__((visibility("default"), used)) const unsigned long long x86sim_a64_dyld_patches = 2;

namespace a64 {

// Header::installName() for a JustInTimeLoader, in arm64, placed in the zero padding at the end of dyld_sim's __TEXT
// (after __unwind_info). x19 = JustInTimeLoader*, [x19+0x20] = its mach header. Returns x0 = the LC_ID_DYLIB name (or
// ""), x1 = its length; clobbers x2-x7. Guest code rather than an svc: it is called ~14M times in SpringBoard's
// prepare, and an svc leaves the JIT's run loop each time (5 s of the 6 s left).
static const uint32_t kInstallName[] = {
    0xf9401262u,  // ldr  x2, [x19, #0x20]
    0xb9401043u,  // ldr  w3, [x2, #0x10]       ncmds
    0x91008044u,  // add  x4, x2, #0x20         first load command
    0x34000123u,  // cbz  w3, none
    0xb9400085u,  // loop: ldr w5, [x4]         cmd
    0x710034bfu,  // cmp  w5, #0xd              LC_ID_DYLIB
    0x54000120u,  // b.eq found
    0xb9400486u,  // ldr  w6, [x4, #4]          cmdsize
    0x34000086u,  // cbz  w6, none
    0x8b060084u,  // add  x4, x4, x6
    0x71000463u,  // subs w3, w3, #1
    0x54ffff21u,  // b.ne loop
    0x10000160u,  // none: adr x0, empty
    0xd2800001u,  // mov  x1, #0
    0xd65f03c0u,  // ret
    0xb9400886u,  // found: ldr w6, [x4, #8]    name offset
    0x8b060080u,  // add  x0, x4, x6
    0xaa0003e1u,  // mov  x1, x0
    0x38401427u,  // strlen: ldrb w7, [x1], #1
    0x35ffffe7u,  // cbnz w7, strlen
    0xcb000021u,  // sub  x1, x1, x0
    0xd1000421u,  // sub  x1, x1, #1
    0xd65f03c0u,  // ret
    0x00000000u,  // empty: ""
};
// JustInTimeLoader::matchesPath+0x44: 0x1f2f4 in 27.0/27.1, 0x1f378 in 27.2 (Speed 24: found by its code, so any
// 27.x build gets it: "bl Loader::image" (same distance in every build so far); "add x0, sp, #8"; "bl installName")
constexpr u64 kSearchLo = 0x1000, kSearchHi = 0x40000;
// mach_o::GenericTrie::find(CString name, bool skip_underscore): export tries, and the dyld cache's path trie, which dyld
// asks about every variant of every dependency's path (~100-byte paths). Apple's compares and skips an edge's bytes one
// at a time (~10 instructions each, a call per equal byte): 12-16% of what loading an app's libraries costs here. This
// one takes 8 bytes at a time; same bounds checks, failures and results (tests/arm64/dyldfuncs.c compares them, broken
// tries too). Guest code, as kInstallName (source: dyldsim.s). X86SIM_A64_DYLD_ROUTINES=0 keeps Apple's
// (this and the three below).
static const uint32_t kTrieFind[] = {
    0xa9401404u, 0xb40011c5u, 0xd280000au, 0x12000067u, 0xd10004b1u, 0xb200c3f0u, 0x386a688bu, 0x92401969u, 0x363801cbu, 0xd28000ecu,
    0xeb11015fu, 0x54001080u, 0x9100054au, 0x386a688bu, 0x92401963u, 0x9acc2063u, 0xaa030129u, 0x363800abu, 0xf100e19fu, 0x91001d8cu,
    0x54fffec9u, 0x1400007au, 0xcb0a022cu, 0xb5000042u, 0xb5000de9u, 0xeb0c013fu, 0x54000ea8u, 0x8b09014au, 0x9100054au, 0xeb05015fu,
    0x54000e22u, 0x386a688du, 0x34000dedu, 0x9100054au, 0xeb05015fu, 0x54000d82u, 0x386a688bu, 0xaa0103eeu, 0xaa0203efu, 0x52800020u,
    0x340007cbu, 0x370004c7u, 0xcb0a00acu, 0xf100219fu, 0xfa4829e0u, 0x540002c3u, 0xf86a688bu, 0xf94001ccu, 0xca0c016bu, 0xb500012bu,
    0x9100214au, 0x910021ceu, 0xd10021efu, 0xeb05015fu, 0x54000b22u, 0x386a688bu, 0x35fffe4bu, 0x1400002eu, 0xdac0016bu, 0xdac0116bu,
    0xd343fd6bu, 0x8b0b014au, 0x8b0b01ceu, 0xcb0b01efu, 0x386a688bu, 0x340004cbu, 0x1400000fu, 0xb40001cfu, 0x394001ccu, 0x6b0c017fu,
    0x54000161u, 0x910005ceu, 0xd10005efu, 0x9100054au, 0xeb05015fu, 0x54000882u, 0x386a688bu, 0x35fffbabu, 0x14000019u, 0x71017d7fu,
    0x54ffff20u, 0x52800000u, 0xcb0a00acu, 0xf100219fu, 0x54000103u, 0xf86a688bu, 0xcb10016cu, 0x8a2b018cu, 0xf201c18cu, 0x54000121u,
    0x9100214au, 0x17fffff7u, 0xb400066cu, 0x386a688bu, 0x3400012bu, 0x9100054au, 0xd100058cu, 0x17fffffbu, 0xdac0018cu, 0xdac0118cu,
    0x8b4c0d4au, 0x14000002u, 0x520000e0u, 0x9100054au, 0xeb05015fu, 0x540004c0u, 0x386a688bu, 0x92401969u, 0x363801cbu, 0xd28000ecu,
    0xeb11015fu, 0x54000400u, 0x9100054au, 0x386a688bu, 0x92401963u, 0x9acc2063u, 0xaa030129u, 0x363800abu, 0xf100e19fu, 0x91001d8cu,
    0x54fffec9u, 0x14000016u, 0xb40002a9u, 0xeb05013fu, 0x54000262u, 0x350000a0u, 0x9100054au, 0x510005adu, 0x35fff44du, 0x1400000eu,
    0xaa0e03e1u, 0xaa0f03e2u, 0xaa0903eau, 0x52800007u, 0x17ffff80u, 0x9100054au, 0x8b0a008au, 0xb100053fu, 0x9a890189u, 0xa900250au,
    0x52800029u, 0x39004109u, 0xd65f03c0u, 0x3900011fu, 0x3900411fu, 0xd65f03c0u,
};
// Apple's, up to its first loop: identical in every build it is looked up in
constexpr uint32_t kTrieFindSig[] = {0xd10183ffu, 0xa90167fau, 0xa9025ff8u, 0xa90357f6u, 0xa9044ff4u, 0xa9057bfdu, 0x910143fdu,
                                     0xaa0803f3u, 0xf9400408u, 0xb4000fe8u, 0xaa0303f4u, 0xaa0203f6u, 0xaa0103f7u, 0xaa0003f5u};
// dyld_sim's own strlen / strnlen / memcmp (byte loops, or nearly), which its load command and path checks call: another
// ~8% of loading an app's libraries. 8 bytes at a time, same results.
static const uint32_t kStrlen[] = {
    0x927df008u, 0xd37df00bu, 0x9280000au, 0xb200c3ecu, 0xf9400109u, 0x9acb214au, 0xaa2a0129u, 0xcb0c012au, 0x8a29014au, 0xf201c14au,
    0x54000061u, 0xf8408d09u, 0x17fffffbu, 0xdac0014au, 0xdac0114au, 0x8b4a0d08u, 0xcb000100u, 0xd65f03c0u,
};
static const uint32_t kStrnlen[] = {
    0xb4000381u, 0xab01000du, 0xda9f31adu, 0x927df008u, 0xd37df00bu, 0x9280000au, 0xb200c3ecu, 0xf9400109u, 0x9acb214au, 0xaa2a0129u,
    0xcb0c012au, 0x8a29014au, 0xf201c14au, 0x540000c1u, 0x91002108u, 0xeb0d011fu, 0x54000142u, 0xf9400109u, 0x17fffff8u, 0xdac0014au,
    0xdac0114au, 0x8b4a0d08u, 0xcb000100u, 0xeb01001fu, 0x9a813000u, 0xd65f03c0u, 0xaa0103e0u, 0xd65f03c0u, 0xd2800000u, 0xd65f03c0u,
};
static const uint32_t kMemcmp[] = {
    0xf100205fu, 0x54000223u, 0xf8408408u, 0xf8408429u, 0xeb09011fu, 0x54000061u, 0xd1002042u, 0x17fffff9u, 0xca09010au, 0xdac0014au,
    0xdac0114au, 0x927d094au, 0x9aca2508u, 0x9aca2529u, 0x12001d08u, 0x12001d29u, 0x4b090100u, 0xd65f03c0u, 0xb4000102u, 0x38401408u,
    0x38401429u, 0xd1000442u, 0x6b09011fu, 0x54ffff60u, 0x4b090100u, 0xd65f03c0u, 0x52800000u, 0xd65f03c0u,
};
// mach_o::Header::addressInCodeSection(address): whether a symbol is code, asked for every symbol that is bound (~17 ms of
// an app's start, 0.7% of a launch, through three nested blocks that make a SectionInfo of every section). The sections in a
// plain loop, same rules. What it does not take (a 32-bit header or segment, a header cut short) goes to Apple's: its last word but one is
// that function's first instruction, a branch to the second follows (replace_function's `on`).
static const uint32_t kCodeSection[] = {
    0xa9402809u, 0x52800000u, 0xf1006d5fu, 0x540006c9u, 0xb940012cu, 0x529f59edu, 0x72bfddadu, 0x6b0d019fu, 0x54000621u, 0xb940112bu,
    0xd280040cu, 0x340005abu, 0x5100056bu, 0x9100218du, 0xeb0a01bfu, 0x54000522u, 0x8b0c012eu, 0x29403dcdu, 0x720005ffu, 0x540004a1u,
    0x71001dffu, 0x54000469u, 0x8b0f018cu, 0xeb0a019fu, 0x54000408u, 0x710005bfu, 0x540003e0u, 0x710065bfu, 0x54fffde1u, 0x710121ffu,
    0x54fffda3u, 0xb94041d0u, 0x52800a11u, 0x9bb17e11u, 0x91012231u, 0xeb0f023fu, 0x54fffce1u, 0xb9402dd1u, 0xb94035cdu, 0x2a0d0231u,
    0x35fffc71u, 0x910121ceu, 0x34fffc30u, 0x51000610u, 0xa9423dcdu, 0x910141ceu, 0xeb0101bfu, 0x54ffff68u, 0x8b0f01afu, 0xeb0f003fu,
    0x54ffff02u, 0xb85f01cdu, 0x5280800fu, 0x72b0000fu, 0x6a0f01bfu, 0x1a9f07e0u, 0xd65f03c0u, 0xd101c3ffu,
};
constexpr uint32_t kStrlenSig[] = {0xaa0003e8u, 0xf2400809u, 0x540001c0u, 0x39400008u, 0x340004a8u, 0xcb090008u, 0x91002108u};
constexpr uint32_t kStrnlenSig[] = {0xb4000141u, 0xaa0003e8u, 0xd2800000u, 0x38606909u, 0x340000a9u, 0x91000400u, 0xeb00003fu};
constexpr uint32_t kMemcmpSig[] = {0xb40000e2u, 0x38401408u, 0x38401429u, 0x6b090108u, 0x54000081u, 0xf1000442u, 0x54ffff61u};
constexpr uint32_t kCodeSectionSig[] = {0xd101c3ffu, 0xa9054ff4u, 0xa9067bfdu, 0x910183fdu, 0x9100c3e8u, 0xa90323ffu, 0xb0000069u, 0xfd42f120u,
                                        0xfd0023e0u, 0x390123ffu, 0xd0000129u, 0x91022129u, 0xf90003e9u, 0xb0000069u, 0xfd42f520u, 0xfd0007e0u,
                                        0x90000009u};
constexpr u64 kTextPad = 0x5b000, kTriePad = 0x5b100, kStringPad = 0x5b400, kSectionPad = 0x5b600;  // __unwind_info ends at 0x5914c, __TEXT at 0x5c000

// Speed 28: the loaded-image scans themselves. JustInTimeLoader::loadDependents (one per dependent path) and
// Loader::getLoader (one per path variant) walk the whole loaded-loader vector calling Loader::matchesPath on each:
// ~900 loaders per lookup, O(images^2) per process. With the Speed 6 install-name routine it was still ~45% of
// Preferences' running guest samples in its first 10 s (~1.2 s of dyld_sim prepare; every process pays it). The loop
// head ("ldr w8, [vector, #gen]") is read by the JIT as "svc #kDyldScanSvcA/B" (MemoryReadCode, like swiftconf; guest
// memory is not written). The handler runs the same walk natively: the same order, the same matchesPath for a
// JustInTimeLoader (path strcmp; dylibs: LC_ID_DYLIB name, as the Speed 6 routine). A loader with a PseudoDylib, one
// that is not a JustInTimeLoader, or an invalidated vector resumes the guest's own instructions for that iteration.
// X86SIM_A64_DYLD_SCAN=0 turns it off (the image keeps the old blocks of the loops until dyld_sim's chunk is rebuilt).
namespace {
// loop A (loadDependents block): head .. "b head"; loop B (getLoader block): head .. "b.ne head; b done"
constexpr uint32_t kLoopA[] = {0xb9404328u, 0x6b1b011fu, 0x54000141u, 0xf8408757u, 0xf9401e61u, 0xaa1703e0u, 0xaa1503e2u,
                               0u, 0x35000320u, 0xf100239cu, 0x54000300u, 0x17fffff5u};
constexpr uint32_t kLoopB[] = {0xb9402348u, 0x6b1c011fu, 0x540002e1u, 0xf9400377u, 0xf9401e81u, 0xaa1703e0u, 0xaa1303e2u,
                               0u, 0x340001a0u};
u64 g_loop_a = 0, g_loop_b = 0;
constexpr uint32_t kJitLoaderMagic = 0x6c347964u;  // 'l4yd'

u64 find_loop(u64 slide, const uint32_t *w, size_t n) {
    for (u64 a = kSearchLo; a + 4 * n < kSearchHi; a += 4) {
        const auto *q = (const uint32_t *)(slide + a);
        size_t i = 0;
        for (; i < n; i++)
            if (w[i] ? q[i] != w[i] : (q[i] >> 26) != 0x25) break;
        if (i == n) return slide + a;
    }
    return 0;
}

// An image's load commands. Outside the dyld cache's code they are read through a copy (process_vm_readv): a header
// that is not mapped must not take the process down from native code (#231's "fatal native fault" here, guest pc in
// getLoader's scan). In it, where nearly all of a process's ~1300 images are, they are read in place: two system calls
// per image, twice per process, were ~1% of a boot. false: not readable, or sizeofcmds over 1 MB.
struct LoadCommands { uint32_t ncmds = 0, size = 0; const char *p = nullptr; std::string copy; };
bool load_commands(u64 mh, LoadCommands &c) {
    auto rd = [](u64 a, void *out, size_t n) {
        iovec l{out, n}, r{(void *)a, n};
        return !n || process_vm_readv(getpid(), &l, 1, &r, 1, 0) == (ssize_t)n;
    };
    uint32_t h[8];
    if (in_cache_text(mh, sizeof h)) memcpy(h, (const void *)mh, sizeof h);
    else if (!rd(mh, h, sizeof h)) return false;
    c.ncmds = h[4], c.size = h[5];
    if (c.size > (1u << 20)) return false;
    c.p = (const char *)(mh + 0x20);
    if (in_cache_text(mh, 0x20 + c.size)) return true;
    c.copy.resize(c.size);
    c.p = c.copy.data();
    return rd(mh + 0x20, c.copy.data(), c.size);
}

// A dylib's install name (its LC_ID_DYLIB) as dyld's Header::installName finds it: load commands walked within
// sizeofcmds, a command shorter than 8 bytes or past the end stops the walk with no name (dyld's "malformed load
// command": that loader then matches by its path only). false: not readable; the guest's own instructions do that loader.
bool install_name(u64 mh, std::string &out) {
    out.clear();
    LoadCommands c;
    if (!load_commands(mh, c)) return false;
    const uint32_t ncmds = c.ncmds, size = c.size;
    const char *lcs = c.p;
    for (uint32_t i = 0, off = 0; i < ncmds; i++) {
        if (off + 8 > size) return true;
        uint32_t cmd, csize;
        memcpy(&cmd, &lcs[off], 4), memcpy(&csize, &lcs[off + 4], 4);
        if (csize < 8 || csize > size - off) return true;
        if (cmd == 0xd) {
            uint32_t name = 0;
            if (csize >= 12) memcpy(&name, &lcs[off + 8], 4);
            if (name >= csize) return true;
            const char *n = &lcs[off + name];
            out.assign(n, strnlen(n, csize - name));
            return true;
        }
        off += csize;
    }
    return true;  // a dylib without LC_ID_DYLIB: "" as Header::installName
}

// Perf 3: a loader's path and install name (its LC_ID_DYLIB) as length + hash, computed once per loader: the scan
// compared every loader's full path with strcmp (simulator paths share a ~150-byte prefix) and walked a dylib's load
// commands for its install name, per loader, per lookup (~1300 loaders, thousands of lookups per process). The hashes
// only skip loaders that cannot match; a candidate is still compared in full, so the answer is the same. An entry is
// recomputed when the address holds a different loader (its mach header or flags word differ: reuse after dlclose).
// The install name is read only once the path did not match (as matchesPath: a loader matched by its path is never
// read), and again to compare a candidate, not kept: with their names 1300 loaders were 250 KB in every process.
u32 str_hash(const char *s, size_t n) {
    u64 h = 0xcbf29ce484222325ull;
    for (size_t i = 0; i < n; i++) h = (h ^ (uint8_t)s[i]) * 0x100000001b3ull;
    return (u32)(h ^ h >> 32);
}
uint16_t short_len(size_t n) { return (uint16_t)std::min<size_t>(n, 0xffff); }
// The bits of a loader's flags word that do not change while it lives: its path's offset and whether it is a dylib. The
// others tell how far it is loaded; with them, what is kept of a loader was made anew at every image load.
constexpr u64 kLdId = 0xffffull | 1ull << 20;
struct LdInfo {
    u64 mh = 0;
    u32 f : 24 = 0;       // its kLdId bits
    int32_t in_state : 8 = 0;  // 0 not read yet, 1 read, -1 not readable: the guest does this loader
    u32 path_hash = 0, in_hash = 0;
    uint16_t path_len = 0, in_len = 0;
};
static_assert(sizeof(LdInfo) == 24);
std::mutex g_ld_mu;  // held for a whole dyld_scan_step
const bool g_ld_cache = !(getenv("X86SIM_A64_DYLD_SCAN_CACHE") && atoi(getenv("X86SIM_A64_DYLD_SCAN_CACHE")) == 0);
// Brings e up to date with the loader at ld
void ld_info(LdInfo &e, u64 ld) {
    const u64 mh = *(const u64 *)(ld + 0x20);
    const u32 f = *(const u64 *)(ld + 0x28) & kLdId;
    if (e.mh == mh && e.f == f && e.path_len) return;
    const char *p = (const char *)(ld + (f & 0xffff));
    const size_t pl = strlen(p);
    e = LdInfo{};
    e.mh = mh, e.f = f, e.path_hash = str_hash(p, pl), e.path_len = short_len(pl);
}
void read_install_name(LdInfo &e) {
    if (e.in_state) return;
    std::string in;
    e.in_state = install_name(e.mh, in) ? 1 : -1;
    e.in_hash = str_hash(in.data(), in.size()), e.in_len = short_len(in.size());
}

// 1 match, 0 no match, -1 the guest must do this one. ph: str_hash(path, plen); e: what is known of the loader, or null
int matches(u64 ld, const char *path, size_t plen, u32 ph, LdInfo *e = nullptr) {
    if (*(const uint32_t *)ld != kJitLoaderMagic) return -1;
    const u64 f = *(const u64 *)(ld + 0x28);
    if (e) ld_info(*e, ld);
    if ((!e || (e->path_hash == ph && e->path_len == short_len(plen))) && !strcmp(path, (const char *)(ld + (f & 0xffff)))) return 1;
    if (f & (1u << 20)) {
        if (e) {
            read_install_name(*e);
            if (e->in_state < 0) return -1;
        }
        if (!e || (e->in_hash == ph && e->in_len == short_len(plen))) {
            std::string in;
            if (!install_name(*(const u64 *)(ld + 0x20), in)) return -1;
            if (in.size() == plen && !memcmp(in.data(), path, plen)) return 1;
        }
    }
    return *(const u64 *)(ld + 0x68) ? -1 : 0;
}

// The scans' index: which loaders a path can match, by path and install name hash. A process looks tens of thousands of
// paths up among its ~1300 loaders, and walking them all was the largest cost of the scans (~1.5% of a boot's CPU). It
// only skips loaders matches() answers 0 for: the first one it does not skip is still decided by matches(), in the
// loop below. Loaders the guest may have to do (not a JustInTimeLoader, a PseudoDylib, an unreadable header) are never
// skipped. RuntimeState::add bumps the generation once per loader, so a generation and a count that moved together mean
// the vector only grew (the loaders before are compared too); anything else indexes it anew. The newest loader is left
// out until another follows it: dyld may still be completing it (a PseudoDylib is set after the add).
// X86SIM_A64_DYLD_SCAN_VERIFY=1 also walks what was skipped and logs a loader that would have matched.
struct ScanIndex {
    uint32_t gen = 0;
    std::vector<u64> lds;         // the loaders indexed: the vector's, in order, without its last
    std::vector<LdInfo> infos;    // of them
    std::vector<uint16_t> slots;  // place in the vector + 1 by path hash and by install name hash, probed linearly; 0: free
    size_t used = 0;              // of slots
    std::vector<u32> odd;         // ascending: never skipped
    u64 last = 0;                 // the vector's last loader, and
    LdInfo last_info;
    void place(u32 hash, size_t i) {
        size_t h = hash & (slots.size() - 1);
        while (slots[h]) h = (h + 1) & (slots.size() - 1);
        slots[h] = (uint16_t)(i + 1), used++;
    }
    void place(size_t i) {
        const LdInfo &e = infos[i];
        place(e.path_hash, i);
        if (e.in_state > 0 && e.in_hash != e.path_hash) place(e.in_hash, i);
    }
};
std::vector<std::pair<u64, ScanIndex>> g_scans;  // by the lsl::Vector's address: getLoader walks two (loaded, delay-loaded)
const bool g_scan_verify = getenv("X86SIM_A64_DYLD_SCAN_VERIFY") && atoi(getenv("X86SIM_A64_DYLD_SCAN_VERIFY")) != 0;
ScanIndex &scan_index(u64 vec) {
    for (auto &[v, ix] : g_scans) if (v == vec) return ix;
    return g_scans.emplace_back(vec, ScanIndex{}).second;
}

void update(ScanIndex &ix, const u64 *vec, size_t want, uint32_t gen) {
    const size_t had = ix.lds.size();
    const bool grew = want >= had && gen - ix.gen == (uint32_t)(want - had) && !memcmp(ix.lds.data(), vec, 8 * had);
    ScanIndex old;
    if (!grew) std::swap(ix, old);  // its infos are used again: after a dlclose most loaders are where they were, or near
    ix.gen = gen;
    ix.lds.reserve(want + (want == had ? 0 : 32)), ix.infos.reserve(want + (want == had ? 0 : 32));
    size_t from = 0;
    for (size_t i = ix.lds.size(); i < want; i++) {
        const u64 ld = vec[i];
        LdInfo e;
        for (size_t k = from; k < old.lds.size() && k < from + 8; k++)
            if (old.lds[k] == ld) { e = old.infos[k], from = k + 1; break; }
        if (*(const uint32_t *)ld != kJitLoaderMagic) {
            ix.odd.push_back((u32)i);
        } else {
            ld_info(e, ld);
            if (*(const u64 *)(ld + 0x28) & (1u << 20)) read_install_name(e);
            if (e.in_state < 0 || !e.path_len || *(const u64 *)(ld + 0x68)) ix.odd.push_back((u32)i);
        }
        ix.lds.push_back(ld), ix.infos.push_back(e);
        if (e.path_len) {
            if ((ix.used + 2) * 3 > ix.slots.size() * 2) {
                ix.slots.assign(std::max<size_t>(64, ix.slots.size() * 2), 0), ix.used = 0;
                for (size_t k = 0; k < i; k++) if (ix.infos[k].path_len) ix.place(k);
            }
            ix.place(i);
        }
    }
}

// g_ld_mu held; the position of the first loader from `start` on that matches() does not answer 0 for, or count
size_t scan_from(ScanIndex &ix, const u64 *vec, size_t count, uint32_t gen, size_t start, const char *path, size_t plen, u32 ph) {
    const size_t want = count - 1;
    if (count > 0xffff) return start;
    if (gen != ix.gen || want != ix.lds.size()) update(ix, vec, want, gen);
    size_t best = count;
    if (!ix.slots.empty())
        for (size_t h = ph & (ix.slots.size() - 1); ix.slots[h]; h = (h + 1) & (ix.slots.size() - 1)) {
            const size_t i = ix.slots[h] - 1;
            LdInfo &e = ix.infos[i];
            if ((e.path_hash == ph || e.in_hash == ph) && i >= start && i < best && matches(vec[i], path, plen, ph, &e)) best = i;
        }
    for (auto o = std::lower_bound(ix.odd.begin(), ix.odd.end(), start); o != ix.odd.end() && *o < best; ++o)
        if (matches(vec[*o], path, plen, ph, &ix.infos[*o])) best = *o;
    if (best == count) {
        if (ix.last != vec[want]) ix.last = vec[want], ix.last_info = {};
        if (matches(vec[want], path, plen, ph, &ix.last_info)) best = want;
    }
    if (g_scan_verify)
        for (size_t i = start; i < best; i++)
            if (matches(vec[i], path, plen, ph))
                logf("dyld_sim loader scan: loader %zu of %zu skipped, but it matches %s (index: %zu)", i, count, path, best);
    return best;
}
}  // namespace

// Perf 23: dyld4::APIs::findImageMappedAt (dladdr, dyld_image_header_containing_address,
// dyld_image_path_containing_address, ...: libxpc, os_activity, Swift and ObjC metadata lookups ask it for an address's
// image many times a second) walks every loaded loader calling Loader::contains, and a JustInTimeLoader's contains
// walks the image's load commands twice through blocks (preferredLoadAddress, then forEachSegment) for every loader
// whose mach header is below the address: about half of ~900 per lookup. Under the JIT that was ~7% of SpringBoard's
// CPU closing and opening apps. The loop head of its block_invoke_2 ("ldr w8, [state, #gen]") reads as
// "svc #kDyldFindSvc"; the handler does the same walk natively, in the same order with the same hidden-flag test, and a
// JustInTimeLoader's segments (LC_SEGMENT_64: start = vmaddr + mh - __TEXT's vmaddr, size, initprot) are read once per
// loader (process_vm_readv: an unreadable header resumes the guest, as in install_name) and kept until the address
// holds another loader. Found: the guest's found path with contains' three results on its stack, as contains leaves
// them. A loader that is not a JustInTimeLoader, one with a PseudoDylib, a 32-bit or malformed load command, or an
// invalidated vector resume the guest's own instructions for that iteration. A lookup from the loop's start is answered
// from an index of every loader's segments (sorted; rebuilt when the vector's address, count or generation change),
// without __PAGEZERO-like segments below their mach header (contains never matches below it). Measured on SpringBoard
// closing and opening apps: findImageMappedAt from ~3% of its CPU to ~1%, dyld_sim's self time from ~7% to ~2%.
// X86SIM_A64_DYLD_FIND=0 turns it off, X86SIM_A64_DYLD_FIND_INDEX=0 keeps the
// walk only, X86SIM_A64_DYLD_FIND_VERIFY=1 also walks each indexed lookup and logs any answer that differs. Like the
// loops above, an AOT image keeps dyld_sim's old block until its chunk is rebuilt
// (x86sim aot build --only usr/lib/dyld_sim --force).
namespace {
struct LoopWord { uint32_t v, mask; };
// 27.2's block_invoke_2 from the loop head; branch and call targets masked
constexpr LoopWord kLoopC[] = {
    {0xb9404288u, ~0u}, {0x6b17011fu, ~0u}, {0x54000001u, 0xff00001fu}, {0xf94002d5u, ~0u}, {0x79400aa8u, ~0u},
    {0x53010508u, ~0u}, {0x3941c269u, ~0u}, {0x6b09011fu, ~0u}, {0x54000001u, 0xff00001fu}, {0xa9017fffu, ~0u},
    {0xf9401a62u, ~0u}, {0x39003fffu, ~0u}, {0x910063e3u, ~0u}, {0x910043e4u, ~0u}, {0x91003fe5u, ~0u},
    {0xaa1503e0u, ~0u}, {0xaa1403e1u, ~0u}, {0x94000000u, 0xfc000000u}, {0x35000000u, 0xff00001fu},
    {0x910022d6u, ~0u}, {0xf1002318u, ~0u}, {0x54000001u, 0xff00001fu}, {0x14000000u, 0xfc000000u},
};
u64 g_loop_c = 0;
u64 find_loop_masked(u64 slide, const LoopWord *w, size_t n) {
    for (u64 a = kSearchLo; a + 4 * n < kSearchHi; a += 4) {
        const auto *q = (const uint32_t *)(slide + a);
        size_t i = 0;
        for (; i < n; i++)
            if ((q[i] & w[i].mask) != w[i].v) break;
        if (i == n) return slide + a;
    }
    return 0;
}
struct Seg { u64 start, size; uint8_t prot; };
struct LdSegs { u64 mh = 0, f = 0; int8_t state = 0; std::vector<Seg> segs; };  // state 1 read, -1 the guest's
std::mutex g_seg_mu;
std::unordered_map<u64, LdSegs> g_segs;
// The segments as JustInTimeLoader::contains sees them; false where it must be the guest's (unreadable, malformed,
// LC_SEGMENT): forEachLoadCommand's own checks (a command under 8 bytes or past sizeofcmds) end its walk with an error.
bool read_segs(u64 mh, std::vector<Seg> &out) {
    out.clear();
    LoadCommands c;
    if (!load_commands(mh, c)) return false;
    const uint32_t ncmds = c.ncmds, size = c.size;
    const char *lcs = c.p;
    u64 text = 0;
    bool have_text = false;
    struct Raw { u64 vm, vs; uint8_t prot; };
    std::vector<Raw> raw;
    for (uint32_t i = 0, off = 0; i < ncmds; i++) {
        if (off + 8 > size) return false;
        uint32_t cmd, csize;
        memcpy(&cmd, &lcs[off], 4), memcpy(&csize, &lcs[off + 4], 4);
        if (csize < 8 || csize > size - off) return false;
        if (cmd == 0x1) return false;
        if (cmd == 0x19) {
            if (csize < 0x48) return false;
            u64 vm, vs;
            uint32_t initprot;
            memcpy(&vm, &lcs[off + 0x18], 8), memcpy(&vs, &lcs[off + 0x20], 8), memcpy(&initprot, &lcs[off + 0x3c], 4);
            const char *name = &lcs[off + 8];
            if (!have_text && strnlen(name, 16) == 6 && !memcmp(name, "__TEXT", 6)) text = vm, have_text = true;
            raw.push_back({vm, vs, (uint8_t)initprot});
        }
        off += csize;
    }
    const u64 slide = mh - text;
    for (const Raw &s : raw) out.push_back({s.vm + slide, s.vs, s.prot});
    return true;
}
LdSegs &segs_of(u64 ld) {  // g_seg_mu held; ld a JustInTimeLoader
    const u64 mh = *(const u64 *)(ld + 0x20), f = *(const u64 *)(ld + 0x28);
    LdSegs &e = g_segs[ld];
    if (e.mh != mh || ((e.f ^ f) & kLdId) || !e.state) {
        e.mh = mh, e.f = f;
        e.state = read_segs(mh, e.segs) ? 1 : -1;
    }
    return e;
}
// The index: every loader's segments sorted by start, for a vector whose loaders are all JustInTimeLoaders without a
// PseudoDylib whose segments were read. Where segments overlap (the shared cache images' common __LINKEDIT), the first
// in vector order that holds the address and passes the scan's tests (the hidden flag, "address below the mach header")
// answers, as in the scan. Built for one (vector, count, generation); any other shape, or a vector the index cannot
// take, is scanned loader by loader as before.
// Kept from one build to the next: a launch asks between its library loads, and each load makes a new generation (about
// 1400 loaders, 5600 segments). Loaders are appended, so only the new ones' segments are read, sorted and merged in; a
// vector whose earlier loaders changed (a dlclose) is indexed from scratch. In every process, so 16 bytes per loader and per
// segment, and nothing besides (it was 600 KB).
struct Iv {
    u64 start_prot, size_slot;  // start << 8 | initprot, size << 20 | the loader's place in the vector
    u64 start() const { return start_prot >> 8; }
    u64 size() const { return size_slot >> 20; }
    u64 end() const { return start() + size(); }
    uint8_t prot() const { return (uint8_t)start_prot; }
    uint32_t slot() const { return size_slot & 0xfffff; }
};
struct Slot {  // a loader: its address and kLdId's low 16 bits, its mach header and kLdId's bit 20
    u64 ld_f, mh_f;
    static Slot of(u64 ld) {
        const u64 f = *(const u64 *)(ld + 0x28);
        return {ld | f << 48, *(const u64 *)(ld + 0x20) | (f >> 20 & 1) << 63};
    }
    u64 ld() const { return ld_f & 0xffffffffffffull; }
    bool operator==(const Slot &) const = default;
};
struct Overlap { u64 start, end; uint32_t first, last; };  // all[first] ... all[last - 1]
struct Index {
    u64 vec = 0, count = 0;
    uint32_t gen = 0;
    bool ok = false, built = false;
    std::vector<Slot> slots;    // the loaders `all` was made from, in vector order
    std::vector<Iv> all;        // their segments, sorted by start
    std::vector<Overlap> slow;  // sorted, disjoint
};
Index g_idx;
const bool g_find_verify = getenv("X86SIM_A64_DYLD_FIND_VERIFY") && atoi(getenv("X86SIM_A64_DYLD_FIND_VERIFY")) != 0;
// The guest loop's answer, natively: the loader (0 none), or ~0 where a loader is the guest's own
u64 walk(u64 vec, u64 count, u64 addr, uint8_t hidden) {
    for (u64 i = 0; i < count; i++) {
        const u64 ld = *(const u64 *)(vec + 8 * i);
        if (((*(const uint16_t *)(ld + 4) >> 1) & 1) != hidden) continue;
        if (*(const uint32_t *)ld != kJitLoaderMagic) return ~0ull;
        if (addr < *(const u64 *)(ld + 0x20)) continue;
        if (*(const u64 *)(ld + 0x68)) return ~0ull;
        const LdSegs &e = segs_of(ld);
        if (e.state < 0) return ~0ull;
        for (const Seg &sg : e.segs)
            if (sg.start <= addr && addr < sg.start + sg.size) return ld;
    }
    return 0;
}
const bool g_find_index = !(getenv("X86SIM_A64_DYLD_FIND_INDEX") && atoi(getenv("X86SIM_A64_DYLD_FIND_INDEX")) == 0);
const Index &index_for(u64 vec, u64 count, uint32_t gen) {  // g_seg_mu held
    if (g_idx.built && g_idx.vec == vec && g_idx.count == count && g_idx.gen == gen) return g_idx;
    Index &x = g_idx;
    x.vec = vec, x.count = count, x.gen = gen, x.built = true, x.ok = false;
    const auto by_start = [](const Iv &a, const Iv &b) { return a.start() < b.start(); };
    const auto indexable = [](u64 ld) { return *(const uint32_t *)ld == kJitLoaderMagic && !*(const u64 *)(ld + 0x68) && !(ld >> 48) && !(*(const u64 *)(ld + 0x20) >> 48); };
    bool same = x.slots.size() <= count;
    for (u64 i = 0; same && i < x.slots.size(); i++) {
        const u64 ld = *(const u64 *)(vec + 8 * i);
        same = indexable(ld) && x.slots[i] == Slot::of(ld);
    }
    if (!same) x.slots = {}, x.all = {};
    x.slow.clear();
    std::vector<Iv> fresh;
    std::vector<Seg> segs;
    x.slots.reserve(count);
    for (u64 i = x.slots.size(); i < count; i++) {
        const u64 ld = *(const u64 *)(vec + 8 * i);
        bool fits = i < 0xfffff && indexable(ld);
        const u64 mh = fits ? *(const u64 *)(ld + 0x20) : 0;
        fits = fits && read_segs(mh, segs);
        for (const Seg &sg : segs)  // a segment ending at or below the mach header (__PAGEZERO) never holds a match
            if (fits && sg.size && sg.start + sg.size > mh) {
                fits = !(sg.start >> 48) && !(sg.size >> 44);
                fresh.push_back({sg.start << 8 | sg.prot, sg.size << 20 | i});
            }
        if (!fits) {
            x.slots = {}, x.all = {};
            return x;
        }
        x.slots.push_back(Slot::of(ld));
    }
    std::sort(fresh.begin(), fresh.end(), by_start);
    if (!fresh.empty()) {
        std::vector<Iv> merged(x.all.size() + fresh.size());
        std::merge(x.all.begin(), x.all.end(), fresh.begin(), fresh.end(), merged.begin(), by_start);
        x.all.swap(merged);
    }
    for (size_t i = 0; i < x.all.size();) {
        size_t j = i + 1;
        u64 end = x.all[i].end();
        while (j < x.all.size() && x.all[j].start() < end) end = std::max(end, x.all[j].end()), j++;
        if (j != i + 1) x.slow.push_back({x.all[i].start(), end, (uint32_t)i, (uint32_t)j});
        i = j;
    }
    g_idx.ok = true;
    return g_idx;
}
// The segment that answers for addr, or null: the first loader's, in vector order, that holds it
const Iv *find_in(const Index &x, u64 addr, uint8_t hidden) {
    const auto holds = [&](const Iv &v) {
        if (addr < v.start() || addr >= v.end()) return false;
        const u64 ld = x.slots[v.slot()].ld();
        return addr >= *(const u64 *)(ld + 0x20) && ((*(const uint16_t *)(ld + 4) >> 1) & 1) == hidden;
    };
    auto r = std::upper_bound(x.slow.begin(), x.slow.end(), addr, [](u64 a, const Overlap &v) { return a < v.start; });
    if (r != x.slow.begin() && addr < (--r)->end) {
        const Iv *best = nullptr;
        for (uint32_t i = r->first; i < r->last && x.all[i].start() <= addr; i++)
            if ((!best || x.all[i].slot() < best->slot()) && holds(x.all[i])) best = &x.all[i];
        return best;
    }
    const auto it = std::upper_bound(x.all.begin(), x.all.end(), addr, [](u64 a, const Iv &v) { return a < v.start(); });
    return it != x.all.begin() && holds(*std::prev(it)) ? &*std::prev(it) : nullptr;
}
}  // namespace

std::optional<uint32_t> dyld_scan_read_code(u64 a) {
    if (a == g_loop_a && a) return 0xd4000001u | (kDyldScanSvcA << 5);
    if (a == g_loop_b && a) return 0xd4000001u | (kDyldScanSvcB << 5);
    if (a == g_loop_c && a) return 0xd4000001u | (kDyldFindSvc << 5);
    return std::nullopt;
}

// x19 block (address at +0x30, the hidden flag byte at +0x70), x20 RuntimeState (loader vector's generation at
// +0x40), x22 cursor, w23 generation, x24 bytes left. found -> head+0x64 with x21 the loader and [sp+0x18] segment
// start, [sp+0x10] its size, [sp+0xf] its permissions; end -> head+0xfc; invalidated -> head+0x5c; the guest's
// iteration starts at head+0xc.
void dyld_find_step(GuestThread &t) {
    const u64 head = g_loop_c;
    const u64 state = t.x(20), blk = t.x(19);
    const uint32_t gen = (uint32_t)t.x(23);
    const u64 addr = *(const u64 *)(blk + 0x30);
    const uint8_t hidden = *(const uint8_t *)(blk + 0x70);
    u64 cur = t.x(22), left = t.x(24);
    auto guest = [&](u64 pc) { t.set_x(22, cur), t.set_x(24, left), t.jit->SetPC(pc); };
    std::lock_guard<std::mutex> lk(g_seg_mu);
    // From the loop's start only (the whole vector ahead): the index answers for all of it at once.
    const u64 vec = *(const u64 *)(state + 0x28), count = *(const u64 *)(state + 0x30);
    if (g_find_index && cur == vec && left == 8 * count && count && *(const uint32_t *)(state + 0x40) == gen) {
        const Index &ix = index_for(vec, count, gen);
        if (ix.ok) {
            const Iv *hit = find_in(ix, addr, hidden);
            const u64 ld = hit ? ix.slots[hit->slot()].ld() : 0;
            if (g_find_verify) {
                const u64 w = walk(vec, count, addr, hidden);
                if (w != ~0ull && w != ld)
                    logf("dyld_sim findImageMappedAt: index %#llx, walk %#llx for %#llx", (unsigned long long)ld,
                         (unsigned long long)w, (unsigned long long)addr);
            }
            if (hit) {
                const u64 sp = t.sp();
                *(u64 *)(sp + 0x18) = hit->start();
                *(u64 *)(sp + 0x10) = hit->size();
                *(uint8_t *)(sp + 0xf) = hit->prot();
                t.set_x(21, ld);
                cur = vec + 8 * (u64)hit->slot(), left = 8 * (count - hit->slot());
                return guest(head + 0x64);
            }
            cur = vec + 8 * count, left = 0;
            return guest(head + 0xfc);
        }
    }
    for (;;) {
        if (*(const uint32_t *)(state + 0x40) != gen) return guest(head + 0x5c);
        const u64 ld = *(const u64 *)cur;
        if (((*(const uint16_t *)(ld + 4) >> 1) & 1) == hidden) {
            if (*(const uint32_t *)ld != kJitLoaderMagic) return guest(head + 0xc);
            const u64 mh = *(const u64 *)(ld + 0x20);
            if (addr >= mh) {
                if (*(const u64 *)(ld + 0x68)) return guest(head + 0xc);
                const LdSegs &e = segs_of(ld);
                if (e.state < 0) return guest(head + 0xc);
                for (const Seg &s : e.segs) {
                    if (s.start <= addr && addr < s.start + s.size) {
                        const u64 sp = t.sp();
                        *(u64 *)(sp + 0x18) = s.start;
                        *(u64 *)(sp + 0x10) = s.size;
                        *(uint8_t *)(sp + 0xf) = s.prot;
                        t.set_x(21, ld);
                        return guest(head + 0x64);
                    }
                }
            }
        }
        cur += 8;
        left -= 8;
        if (!left) return guest(head + 0xfc);
    }
}

// loop A: x25 state (vector at +0x28, generation +0x40), x26 cursor, w27 generation, x28 bytes left, x21 path,
// x19 block (state at +0x38). found -> head+0x84 (cbnz x23 ...), end -> head+0x88, invalidated -> head+0x30.
// loop B: x26 vector (generation +0x20), x27 cursor, w28 generation, x22 bytes left, x19 path, x20 block.
// found -> head+0x24, end -> head+0x6c, invalidated -> head+0x64; the guest's iteration starts at head+0xc.
void dyld_scan_step(GuestThread &t, bool b) {
    const u64 head = b ? g_loop_b : g_loop_a;
    const u64 vec = t.x(b ? 26 : 25);
    const uint32_t gen = (uint32_t)t.x(b ? 28 : 27);
    const char *path = (const char *)t.x(b ? 19 : 21);
    const u64 state = *(const u64 *)(t.x(b ? 20 : 19) + 0x38);
    const size_t plen = strlen(path);
    const u32 ph = g_ld_cache ? str_hash(path, plen) : 0;
    const int rc = b ? 27 : 26, rn = b ? 22 : 28;
    u64 cur = t.x(rc), left = t.x(rn);
    std::lock_guard<std::mutex> lk(g_ld_mu);
    // the loaders' Vector: data, count (loop A has the RuntimeState, 0x20 before the Vector)
    const u64 first = *(const u64 *)(vec + (b ? 8 : 0x28)), count = *(const u64 *)(vec + (b ? 0x10 : 0x30));
    if (g_ld_cache && left && cur >= first && cur + left == first + 8 * count && *(const uint32_t *)(vec + (b ? 0x20 : 0x40)) == gen) {
        const u64 to = first + 8 * scan_from(scan_index(b ? vec : vec + 0x20), (const u64 *)first, count, gen, (cur - first) / 8, path, plen, ph);
        left -= to - cur, cur = to;
        if (!left) {  // no loader: leave the loop from its last iteration
            cur -= 8, left = 8;
        }
    }
    for (;;) {
        if (*(const uint32_t *)(vec + (b ? 0x20 : 0x40)) != gen) {
            t.set_x(rc, cur), t.set_x(rn, left);
            t.jit->SetPC(head + (b ? 0x64 : 0x30));
            return;
        }
        const u64 ld = *(const u64 *)cur;
        const int m = matches(ld, path, plen, ph);
        if (m < 0) {
            t.set_x(rc, cur), t.set_x(rn, left);
            t.jit->SetPC(head + 0xc);
            return;
        }
        t.set_x(23, ld);
        if (m) {
            t.set_x(0, 1), t.set_x(1, state), t.set_x(2, (u64)path);
            if (!b) cur += 8;  // "ldr x23, [x26], #8" advanced before the call
            t.set_x(rc, cur), t.set_x(rn, left);
            t.jit->SetPC(head + (b ? 0x24 : 0x84));
            return;
        }
        cur += 8;
        left -= 8;
        if (!left) {
            t.set_x(0, 0), t.set_x(1, state), t.set_x(2, (u64)path);
            t.set_x(rc, cur), t.set_x(rn, 0);
            t.jit->SetPC(head + (b ? 0x6c : 0x88));
            return;
        }
    }
}

// Perf 1: dyld4::APIs::dyld_shared_cache_some_image_overridden() returns RuntimeState's overridden-cached-dylib count
// != 0 (JustInTimeLoader::make counts every image loaded from outside the cache at a path the cache has). Our
// libsystem_kernel/platform/pthread stub dylibs (stubdylib.cpp: the native host libraries) are three such images by
// design, so it was always true, and libswiftCore then registers every shared-cache image's conformance section
// (addImageProtocolConformanceBlockCallbackUnsafe) instead of using the cache's precomputed conformance tables:
// swift_conformsToProtocol misses walked 612 cache sections (~346K records) on top of the dyld lookups, ~6M native
// round trips in a cold Settings launch. The stubs carry no Swift conformances and no ObjC classes, so the cache's
// Swift and ObjC tables stay exact for them; every other on-disk copy of a cached image is hidden from dyld_sim
// (host.cpp dyld_hides), so these stubs are the only overrides left. Its "ldr w19, [x0, #0x418]" (the count) reads
// "mov w19, #0". X86SIM_A64_DYLD_OVERRIDES=1 keeps dyld's answer.
// Applied by the AOT builder too (jitcache.cpp), so the image's dyld_sim chunk is translated from the same words.
constexpr uint32_t kOverriddenCount27[] = {0xb9441813u /* ldr w19, [x0, #0x418] */, 0xf9400408u /* ldr x8, [x0, #8] */};
constexpr uint32_t kOverriddenCount26[] = {0x394e3813u /* ldrb w19, [x0, #0x38e] */, 0xf9400408u /* ldr x8, [x0, #8] */};

static void patch_overridden(u64 slide) {
    if (const char *e = getenv("X86SIM_A64_DYLD_OVERRIDES"); e && atoi(e) == 1) return;
    for (u64 a = kSearchLo; a + 8 < kSearchHi; a += 4) {
        auto *q = (uint32_t *)(slide + a);
        if ((q[0] == kOverriddenCount27[0] && q[1] == kOverriddenCount27[1]) ||
            (q[0] == kOverriddenCount26[0] && q[1] == kOverriddenCount26[1])) {
            q[0] = 0x52800013u;  // mov w19, #0
            return;
        }
    }
    logf("dyld_sim some_image_overridden: count load not found; not patched");
}

// Puts `code` at `pad` (zero padding at the end of __TEXT) and a branch to it at the function that starts with `sig`
// (on: and behind it a branch back into that function, after its first instruction)
template <size_t N, size_t M> static void replace_function(u64 slide, const char *what, const uint32_t (&sig)[M], const uint32_t (&code)[N], u64 pad, bool on = false) {
    auto *to = (uint32_t *)(slide + pad);
    for (size_t i = 0; i < N + on; i++)
        if (to[i]) return logf("dyld_sim %s: __TEXT padding in use; not replaced", what);
    for (u64 a = kSearchLo; a + sizeof sig < kSearchHi; a += 4) {
        auto *q = (uint32_t *)(slide + a);
        if (memcmp(q, sig, sizeof sig)) continue;
        memcpy(to, code, sizeof code);
        if (on) to[N] = 0x14000000u | (uint32_t)(((a + 4 - (pad + 4 * N)) >> 2) & 0x3ffffff);  // b
        q[0] = 0x14000000u | (uint32_t)((pad - a) >> 2);  // b
        return;
    }
    logf("dyld_sim %s: not found; not replaced", what);
}

void dyld_sim_patches(u64 slide) {
    if (const char *e = getenv("X86SIM_A64_DYLD_SCAN"); !e || atoi(e) != 0) {
        g_loop_a = find_loop(slide, kLoopA, sizeof kLoopA / 4);
        g_loop_b = find_loop(slide, kLoopB, sizeof kLoopB / 4);
        if (!g_loop_a || !g_loop_b) logf("dyld_sim loader scan: loops not found (%#llx %#llx)", (unsigned long long)g_loop_a, (unsigned long long)g_loop_b);
    }
    if (const char *e = getenv("X86SIM_A64_DYLD_FIND"); !e || atoi(e) != 0) {
        g_loop_c = find_loop_masked(slide, kLoopC, sizeof kLoopC / sizeof kLoopC[0]);
        if (!g_loop_c) logf("dyld_sim findImageMappedAt scan: loop not found; not replaced");
    }
    patch_overridden(slide);
    if (const char *e = getenv("X86SIM_A64_DYLD_ROUTINES"); !e || atoi(e) != 0) {
        replace_function(slide, "trie lookup", kTrieFindSig, kTrieFind, kTriePad);
        replace_function(slide, "strlen", kStrlenSig, kStrlen, kStringPad);
        replace_function(slide, "strnlen", kStrnlenSig, kStrnlen, kStringPad + sizeof kStrlen);
        replace_function(slide, "memcmp", kMemcmpSig, kMemcmp, kStringPad + sizeof kStrlen + sizeof kStrnlen);
        replace_function(slide, "code section check", kCodeSectionSig, kCodeSection, kSectionPad, /*on=*/true);
    }
    if (const char *e = getenv("X86SIM_A64_DYLD_NATIVE"); e && atoi(e) == 0) return;
    // bl Loader::image; add x0, sp, #8; bl Header::installName  ->  bl kInstallName; nop; nop
    uint32_t *p = nullptr;
    // Platforms 1: the bl's distance differs between runtimes (0x9400107a in iOS 27.2, 0x94001077 in tvOS 27.2), so
    // the call is found by the instructions around it: "add x8, sp, #8; mov x0, x19; mov x1, x21" before it
    for (u64 a = kSearchLo + 12; a < kSearchHi && !p; a += 4) {
        auto *q = (uint32_t *)(slide + a);
        if ((q[0] >> 26) == 0x25 && q[1] == 0x910023e0u && (q[2] >> 26) == 0x25 && q[-3] == 0x910023e8u && q[-2] == 0xaa1303e0u
            && q[-1] == 0xaa1503e1u)
            p = q;
    }
    auto *pad = (uint32_t *)(slide + kTextPad);
    if (!p) {
        logf("dyld_sim matchesPath: call not found; not patched");
        return;
    }
    u64 call = (u64)p - slide;
    bool zero = true;
    for (size_t i = 0; i < sizeof kInstallName / 4; i++) zero &= pad[i] == 0;
    if (!zero) {
        logf("dyld_sim matchesPath: __TEXT padding in use; not patched");
        return;
    }
    memcpy(pad, kInstallName, sizeof kInstallName);
    p[0] = 0x94000000u | (uint32_t)(((kTextPad - call) >> 2) & 0x3ffffff);  // bl
    p[1] = 0xd503201fu;  // nop
    p[2] = 0xd503201fu;  // nop
}

// What dyld_sim's start code does first: adds its load address to its own pointers (__DATA_CONST, __DATA: chained fixups
// without imports). Done here, and its chains marked as empty (their starts, in __LINKEDIT), so that these pages are what
// they stay before share_start_pages. mh: its mach header, writable as a whole. Formats it does not know it leaves alone.
void dyld_sim_rebase(u64 mh) {
    auto r32 = [](u64 a) { return *(const uint32_t *)a; };
    u64 linkedit = 0, off = 0, size = 0, lc = mh + 32;
    for (uint32_t i = 0; i < r32(mh + 16); i++, lc += r32(lc + 4)) {
        if (r32(lc) == 0x19 && !strcmp((const char *)lc + 8, "__LINKEDIT")) linkedit = mh + *(const u64 *)(lc + 24) - *(const u64 *)(lc + 40);  // __TEXT is at 0
        if (r32(lc) == 0x80000034u) off = r32(lc + 8), size = r32(lc + 12);
    }
    if (!linkedit || !size) return;
    const u64 fix = linkedit + off, starts = fix + r32(fix + 4);
    const uint32_t n = r32(starts);
    if (r32(fix) != 0 || r32(fix + 16) != 0 || n > 32) return;  // version, imports
    for (int pass = 0; pass < 2; pass++)  // look at all, then change
        for (uint32_t i = 0; i < n; i++) {
            if (!r32(starts + 4 + 4 * i)) continue;
            const u64 seg = starts + r32(starts + 4 + 4 * i);
            const uint32_t page = *(const uint16_t *)(seg + 4), format = *(const uint16_t *)(seg + 6), pages = *(const uint16_t *)(seg + 20);
            auto *start = (uint16_t *)(seg + 22);
            for (uint32_t p = 0; p < pages; p++) {
                if (!pass && (format != 6 /* DYLD_CHAINED_PTR_64_OFFSET */ || (start[p] != 0xffff && start[p] >= page))) return;
                if (!pass || start[p] == 0xffff /* DYLD_CHAINED_PTR_START_NONE */) continue;
                for (u64 a = mh + *(const u64 *)(seg + 8) + p * page + start[p], next = 1; next; a += next) {
                    const u64 v = *(const u64 *)a;  // target 36, high8 8, reserved 7, next 12 (in 4-byte steps), bind 1
                    next = (v >> 51 & 0xfff) * 4;
                    *(u64 *)a = (mh + (v & 0xfffffffffull)) | (v >> 36 & 0xff) << 56;
                }
                start[p] = 0xffff;
            }
        }
}

}  // namespace a64
