// libarm64jit: objc_msgSend fast paths.
//
// Two modes (in preference order):
//   1. Inline x86 probe in dynarmic (default): when a block at _objc_msgSend is translated,
//      EmitInlineObjCMsgSend emits the cache lookup in x86 and FastDispatches to the IMP.
//      No CallSVC, no HostCall spill. X86SIM_A64_INLINE_OBJC=0 disables.
//   2. Legacy svc stub (X86SIM_A64_NATIVE_OBJC=1): patch entry to svc; host C++ probe;
//      SetPC(IMP). Kept for comparison; slower than guest A64 (~1.8×) because of the boundary.
//
// Layout verified against iOS 27.0 sim cache (dyld_sim_shared_cache_arm64):
//   isa mask 0x7ffffffffffff8; cache at class+0x10; HIGH_16_BIG_ADDRS (mask<<48 | buckets);
//   bucket = {imp^class, sel}; scan decrements; no SEL_HASH_SHIFT_XOR on this build.
#include "a64.h"
#include <atomic>
#include <mutex>
#include <unordered_map>
#include <cstdlib>
#include <cstring>
#include <sys/mman.h>

namespace a64 {

namespace {

constexpr u64 kIsaMask = 0x7ffffffffffff8ull;
constexpr u64 kBucketsMask = 0xffffffffffffull;
constexpr u64 kCacheOffset = 0x10;  // offsetof(objc_class, cache)
constexpr u64 kDefaultMsgSend = 0x1c0093800ull;
constexpr u64 kDefaultUncached = 0x1c0093ae0ull;
constexpr u64 kTaggedGetClass = 0x1c0093870ull;  // past b.eq nil inside NilOrTagged

u64 g_msgsend = kDefaultMsgSend;
u64 g_uncached = kDefaultUncached;
u64 g_tagged = kTaggedGetClass;
bool g_inline = false;
bool g_svc_native = false;

std::atomic<u64> g_hits{0}, g_misses{0}, g_nils{0}, g_taggeds{0};
// Plain u64 for lock-inc from emitted x86 (inline path).

static bool is_tagged(u64 obj) {
    return (int64_t)obj < 0;
}

static u64 cache_lookup(u64 cls, u64 sel) {
    u64 mask_and_buckets = GuestThread::rd<u64>(cls + kCacheOffset);
    u64 buckets = mask_and_buckets & kBucketsMask;
    u32 mask = (u32)(mask_and_buckets >> 48);
    if (!buckets) return 0;

    u32 idx = (u32)sel & mask;
    u64 cur = buckets + ((u64)idx << 4);
    u64 first = cur;

    for (;;) {
        u64 stored_imp = GuestThread::rd<u64>(cur);
        u64 bsel = GuestThread::rd<u64>(cur + 8);
        cur -= 16;
        if (bsel == sel) return stored_imp ^ cls;
        if (bsel == 0) return 0;
        if (cur >= buckets) continue;
        break;
    }
    cur = buckets + ((u64)mask << 4);
    for (;;) {
        u64 stored_imp = GuestThread::rd<u64>(cur);
        u64 bsel = GuestThread::rd<u64>(cur + 8);
        cur -= 16;
        if (bsel == sel) return stored_imp ^ cls;
        if (bsel == 0) return 0;
        if (cur > first) continue;
        return 0;
    }
}

void h_objc_msgSend(GuestThread &t, u32) {
    u64 obj = t.x(0);
    u64 sel = t.x(1);

    if (obj == 0) {
        g_nils.fetch_add(1, std::memory_order_relaxed);
        t.set_x(0, 0);
        t.set_x(1, 0);
        t.set_d(0, 0);
        t.set_d(1, 0);
        t.set_d(2, 0);
        t.set_d(3, 0);
        return;
    }

    if (is_tagged(obj)) {
        g_taggeds.fetch_add(1, std::memory_order_relaxed);
        t.jit->SetPC(g_tagged);
        return;
    }

    u64 raw_isa = GuestThread::rd<u64>(obj);
    u64 cls = raw_isa & kIsaMask;
    u64 imp = cache_lookup(cls, sel);
    if (imp) {
        g_hits.fetch_add(1, std::memory_order_relaxed);
        t.jit->SetPC(imp);
        return;
    }

    g_misses.fetch_add(1, std::memory_order_relaxed);
    t.set_x(15, cls);
    t.set_x(16, cls);
    t.jit->SetPC(g_uncached);
}

}  // namespace

static u64 g_bks_text, g_bks_hi;  // BackBoardServices' __TEXT in this runtime's cache (sim_service_patches)
static u64 g_rb_text, g_rb_hi;  // RenderBox's __TEXT in this runtime's cache (sim_service_patches)
static u64 g_objc_text_lo, g_objc_text_hi;  // libobjc's __TEXT (objc_cache_gc_guard)

void native_objc_prepare(const std::string &cache_path) {
    cache_exports(cache_path, "/System/Library/PrivateFrameworks/BackBoardServices.framework/BackBoardServices", nullptr,
                  &g_bks_text, &g_bks_hi, /*optional=*/true);
    // optional: a runtime whose cache has no RenderBox (one not checked: tvOS, visionOS) runs unpatched, not killed
    cache_exports(cache_path, "/System/Library/PrivateFrameworks/RenderBox.framework/RenderBox", nullptr,
                  &g_rb_text, &g_rb_hi, /*optional=*/true);
    cache_exports(cache_path, "/usr/lib/libobjc.A.dylib", nullptr, &g_objc_text_lo, &g_objc_text_hi, /*optional=*/true);
    // X86SIM_A64_GUEST_OBJC=1: leave guest A64 msgSend alone (baseline).
    const char *guest = getenv("X86SIM_A64_GUEST_OBJC");
    if (guest && *guest == '1') return;

    u64 text_lo = 0, text_hi = 0;
    std::vector<u64> addrs;
    // iOS 27.x moved _objc_msgSend into /usr/lib/objc/libobjcMsgSend.dylib; iOS 26.x keeps it in /usr/lib/libobjc.A.dylib.
    auto names = cache_exports(cache_path, "/usr/lib/objc/libobjcMsgSend.dylib", &addrs, &text_lo, &text_hi, /*optional=*/true);
    if (names.empty()) {
        addrs.clear();
        names = cache_exports(cache_path, "/usr/lib/libobjc.A.dylib", &addrs, &text_lo, &text_hi, /*optional=*/true);
    }
    // Platforms 1: __objc_msgSend_uncached is not exported (27.x), and its delta from _objc_msgSend differs across OS
    // versions (+0x2e0 on 27.x, +0x2c0 on 26.x). Decode the unconditional `b __objc_msgSend_uncached` at +0x68 directly.
    g_msgsend = 0;
    g_uncached = 0;
    for (size_t i = 0; i < names.size(); i++) {
        if (addrs[i] == ~0ull) continue;
        if (names[i] == "_objc_msgSend") g_msgsend = addrs[i];
        else if (names[i] == "__objc_msgSend_uncached") g_uncached = addrs[i];
    }
    if (!g_uncached && g_msgsend) {
        if (auto w = cache_read_u32(cache_path, g_msgsend + 0x68); w && (*w >> 26) == 0x05u) {
            const int32_t imm26 = ((int32_t)(*w << 6)) >> 6;
            g_uncached = g_msgsend + 0x68 + (int64_t)imm26 * 4;
        } else {
            g_uncached = g_msgsend + (kDefaultUncached - kDefaultMsgSend);
        }
    }
    if (!patch_found("libobjc objc_msgSend", g_msgsend && g_uncached)) return;
    g_tagged = g_msgsend + (kTaggedGetClass - kDefaultMsgSend);

    // Default: inline x86 probe. Opt out with INLINE_OBJC=0; legacy svc with NATIVE_OBJC=1.
    const char *inline_env = getenv("X86SIM_A64_INLINE_OBJC");
    const char *native_env = getenv("X86SIM_A64_NATIVE_OBJC");
    if (native_env && *native_env == '1') {
        g_svc_native = true;
        g_inline = false;
    } else if (!inline_env || *inline_env != '0') {
        g_inline = true;
        g_svc_native = false;
    }
}

void native_objc_install() {
    if (g_svc_native) {
        static bool done;
        if (done) return;
        done = true;
        u64 addr = g_msgsend;
        u64 page = addr & ~0xfffull;
        u64 len = ((addr + 8 + 0xfff) & ~0xfffull) - page;
        std::lock_guard g(g_text_patch_mu);
        if (mprotect((void *)page, len, PROT_READ | PROT_WRITE | PROT_EXEC)) {
            logf("native objc: mprotect %#lx failed", (unsigned long)page);
            g_svc_native = false;
            return;
        }
        emit_stub((uint32_t *)addr, add_thunk("_objc_msgSend", h_objc_msgSend));
        mprotect((void *)page, len, PROT_READ | PROT_EXEC);
        if (getenv("X86SIM_A64_STATS"))
            logf("native objc: patched _objc_msgSend at %#lx (svc path; uncached %#lx)",
                 (unsigned long)addr, (unsigned long)g_uncached);
        return;
    }
    // Inline path: addresses are wired into each Jit's UserConfig in GuestThread().
    if (g_inline && getenv("X86SIM_A64_STATS"))
        logf("native objc: inline x86 probe at %#lx (uncached %#lx tagged %#lx)",
             (unsigned long)g_msgsend, (unsigned long)g_uncached, (unsigned long)g_tagged);
}

// Speed 5: libobjc frees a class's old method-cache buckets (cache_t::collectNolock) only when
// _collecting_in_critical() finds no thread whose PC is inside objc_msgSend / cache_getImp
// (objc_restartableRanges + thread_get_state). Under the JIT the probe runs as x86: the inline msgSend
// probe and translated blocks have no guest PC inside those ranges, so the check always passed and buckets
// were freed while another thread was still scanning them: SpringBoard SIGSEGVs in lookUpImpOrForward /
// _collecting_in_critical on garbage caches (count=1867017839, 1634885989), the "libobjc lookup crash" of
// Speed 4. Make _collecting_in_critical return true: old buckets are never freed (they stay on objc's
// garbage list; a bounded leak, at most the caches' cumulative growth). X86SIM_A64_OBJC_CACHE_GC=1 restores
// Apple's behaviour.
// Replace a shared-cache function's entry with `mov x0/w0, #ret; ret` when its first instruction matches (the
// cache text is a private mapping), and drop any translation of it (persistent cache / AOT image included).
static bool patch_return(GuestThread &t, u64 addr, uint32_t expect, uint32_t mov_ret, const char *what) {
    auto *p = (uint32_t *)addr;
    if (!patch_found(what, addr && p[0] == expect)) return false;
    u64 page = addr & ~0xfffull, len = ((addr + 8 + 0xfff) & ~0xfffull) - page;
    std::unique_lock g(g_text_patch_mu);
    if (mprotect((void *)page, len, PROT_READ | PROT_WRITE | PROT_EXEC)) {
        logf("patch %s: mprotect %#lx failed", what, (unsigned long)page);
        return false;
    }
    p[0] = mov_ret;
    p[1] = 0xd65f03c0u;  // ret
    mprotect((void *)page, len, PROT_READ | PROT_EXEC);
    g.unlock();
    t.jit->InvalidateCacheRange(addr, 8);
    if (getenv("X86SIM_A64_STATS")) logf("patch %s at %#lx", what, (unsigned long)addr);
    return true;
}

// Platforms 1: _collecting_in_critical is found by its first six instructions in libobjc's text (sub sp, sp, #368; stp x28, x27 / x22, x21 /
// x20, x19 / x29, x30; add x29, sp, #352): one function in iOS 27.2, tvOS 27.2 (0x180062e48) and watchOS 27.2
// (0x18006ee50). Without it, on tvOS, where the cache flush then spun in thread_get_state with the
// runtime lock held: migrationpluginwrapper deadlocked, datamigrator killed it every 30 s and backboardd waited on the
// data migration for good (no home screen).
static u64 find_collecting_in_critical() {
    // 27.x saves x28,x27 (0xa9136ffc) at [sp, #0x130]; 26.x saves x24,x23 (0xa9135ff8).
    static const uint32_t sig27[] = {0xd105c3ffu, 0xa9136ffcu, 0xa91457f6u, 0xa9154ff4u, 0xa9167bfdu, 0x910583fdu};
    static const uint32_t sig26[] = {0xd105c3ffu, 0xa9135ff8u, 0xa91457f6u, 0xa9154ff4u, 0xa9167bfdu, 0x910583fdu};
    u64 hit = 0;
    int n = 0;
    if (g_objc_text_lo && g_objc_text_hi > g_objc_text_lo)
        for (u64 a = g_objc_text_lo; a + sizeof sig27 <= g_objc_text_hi; a += 4)
            if (!memcmp((const void *)a, sig27, sizeof sig27) || !memcmp((const void *)a, sig26, sizeof sig26)) {
                hit = a;
                n++;
            }
    return n == 1 ? hit : 0;
}
void objc_cache_gc_guard(GuestThread &t) {
    if (const char *e = getenv("X86SIM_A64_OBJC_CACHE_GC"); e && atoi(e) == 1) return;
    // sub sp, sp, #368 -> mov w0, #1
    patch_return(t, find_collecting_in_critical(), 0xd105c3ffu, 0x52800020u, "libobjc _collecting_in_critical");
}

// Speed 5: the simulator backboardd has no UI sensor server. BKHIDUISensorCoordinator is compiled out of the sim
// build (only the ivar's type name is left), yet backboardd's Info.plist still declares BKHIDUISensorService in the
// BKSHIDServices domain. BoardServices therefore drops it at its "automatic bootstrap deadline" (a dispatch_async to
// backboardd's main queue, queued when BSServiceManager is created: "no listener at automatic bootstrap deadline")
// and invalidates every client connection ("... because there is no listener"). SpringBoard's
// -[_BKSHIDUISensorOverseer _connectionLock_connectToRemoteServiceIfNeeded] (objc_direct, so not swizzlable)
// activates a fresh connection and aborts (brk, "we must have a remote target") if -remoteTarget is already nil. On
// a Mac the invalidation arrives after -remoteTarget returned (the same backboardd lines appear there and
// SpringBoard carries on with a dead connection, "backboardd must be exiting"). Under a cold JIT SpringBoard's
// activate -> remoteTarget window is long enough for backboardd's reply to win, so cold boots restarted
// SpringBoard 2-6 times. There is no server to reach in the simulator, so the overseer gets no remote target (what
// it ends up with on a Mac too); mode pushes and queries go to nil. X86SIM_A64_UISENSOR=1 leaves it alone.
// Found by its first 9 instructions (one hit in each runtime's BackBoardServices; PineBoard and Carousel use the overseer too).
// visionOS 27.2: the same function with a longer body (cbz x0 to a farther label: b4001840 at 0x1a4c5d93c), so the
// cbz's offset is not compared (mask).
static u64 find_ui_sensor_connect() {
    static const uint32_t sig[] = {0xd102c3ffu, 0xa9075ff8u, 0xa90857f6u, 0xa9094ff4u, 0xa90a7bfdu,
                                   0x910283fdu, 0xb4000000u, 0xaa0003f3u, 0x91004000u};
    static const uint32_t mask[] = {~0u, ~0u, ~0u, ~0u, ~0u, ~0u, 0xff00001fu, ~0u, ~0u};
    constexpr size_t kN = sizeof sig / sizeof sig[0];
    u64 hit = 0;
    int n = 0;
    if (g_bks_hi > g_bks_text)
        for (u64 a = g_bks_text; a + sizeof sig <= g_bks_hi; a += 4) {
            const uint32_t *w = (const uint32_t *)a;
            size_t i = 0;
            while (i < kN && (w[i] & mask[i]) == sig[i]) i++;
            if (i == kN) { hit = a; n++; }
        }
    return n == 1 ? hit : 0;
}
// Issue #333: RenderBox's RB::ImageProvider::wait_for_phase() uses a hardcoded 2000 ms GPU wait timeout
// ({phase2=250, gpu=2000, cpu=5000} ms in RenderBox.__TEXT,__const). On a cold per-app Metal shader cache,
// MTLCompilerService runs un-AOT'd ARM64 LLVM (GPUCompiler.framework) to specialize RenderBox pipelines, which
// takes 1.5-2.5 s (and up to ~14 s when monolithic_metal.pcm is cold) under multi-simulator load, causing
// SwiftUI.ImageRenderer to time out waiting for phase 6 and return a blank transparent [0,0,0,0] image.
// Locate the timeout table via the unique ms->ns deadline sequence in RenderBox.__TEXT and verify all three
// constants before raising the GPU (and CPU) deadline to 30000 ms. X86SIM_A64_RB_TIMEOUT_MS=0 leaves it alone.
static u64 find_rb_image_provider_gpu_timeout() {
    if (!g_rb_text || g_rb_hi <= g_rb_text + 48) return 0;
    u64 hit = 0;
    int n = 0;
    for (u64 a = g_rb_text + 36; a + 12 <= g_rb_hi; a += 4) {
        const auto *w = (const uint32_t *)a;
        // mov w8, #0x4240; movk w8, #0xf, lsl #16 (1_000_000 ns/ms); madd x8, x23, x8, x0
        if (w[0] != 0x52884808u || w[1] != 0x72a001e8u || w[2] != 0x9b0802e8u) continue;
        // adrp x9, ...; add x9, x9, #uimm (loads &gpu_timeout_ms)
        const uint32_t adrp = w[-9], add = w[-8];
        if ((adrp & 0x9f00001fu) != 0x90000009u || (add & 0xffc003ffu) != 0x91000129u) continue;
        const int64_t imm21 = (int64_t)((((adrp >> 5) & 0x7ffffu) << 2) | ((adrp >> 29) & 3u));
        const int64_t sext = (imm21 << 43) >> 43;
        const u64 page = ((a - 36) & ~0xfffull) + ((u64)sext << 12);
        const u64 gpu_va = page + ((add >> 10) & 0xfffu);
        if ((gpu_va & 7u) != 0 || gpu_va < g_rb_text + 8 || gpu_va + 16 > g_rb_hi) continue;
        const auto *tbl = (const uint64_t *)(gpu_va - 8);
        if (tbl[0] != 250 || tbl[1] != 2000 || tbl[2] != 5000) continue;
        hit = gpu_va;
        n++;
    }
    return n == 1 ? hit : 0;
}

static void patch_rb_image_provider_timeout() {
    u64 timeout_ms = 30000;
    if (const char *e = getenv("X86SIM_A64_RB_TIMEOUT_MS")) {
        long v = atol(e);
        if (v <= 0) return;
        timeout_ms = (u64)v;
    }
    if (!g_rb_text) return;  // no RenderBox in this runtime
    u64 gpu_va = find_rb_image_provider_gpu_timeout();
    if (!patch_found("RenderBox ImageProvider timeout", gpu_va)) return;
    u64 page = gpu_va & ~0xfffull;
    u64 len = ((gpu_va + 16 + 0xfff) & ~0xfffull) - page;
    std::lock_guard g(g_text_patch_mu);
    if (mprotect((void *)page, len, PROT_READ | PROT_WRITE | PROT_EXEC)) {
        logf("patch RenderBox ImageProvider timeout: mprotect %#lx failed", (unsigned long)page);
        return;
    }
    auto *slot = (uint64_t *)gpu_va;
    slot[0] = timeout_ms;
    if (timeout_ms > slot[1]) slot[1] = timeout_ms;
    mprotect((void *)page, len, PROT_READ | PROT_EXEC);
    if (getenv("X86SIM_A64_STATS"))
        logf("patch RenderBox ImageProvider GPU timeout 2000 -> %llu ms at %#lx",
             (unsigned long long)timeout_ms, (unsigned long)gpu_va);
}

void sim_service_patches(GuestThread &t) {
    if (const char *e = getenv("X86SIM_A64_UISENSOR"); !e || atoi(e) != 1) {
        if (!g_bks_text) {
            patch_found("BackBoardServices UI sensor connect", false);
        } else {
            // sub sp, sp, #0xb0 -> mov x0, #0
            patch_return(t, find_ui_sensor_connect(), 0xd102c3ffu, 0xd2800000u, "BackBoardServices UI sensor connect");
        }
    }
    patch_rb_image_provider_timeout();
    if (patch_report()) swiftconf_found(), swifttype_found(), astc_found(), lzfse_found(), objc_hfa_found(), audio_found();
}

// libobjc's _headerForAddress(addr): the header_info of the image whose __DATA, __DATA_CONST, ... (four names, a table in
// libobjc) holds addr. inform_duplicate asks it twice for each class name two images implement, and on the simulator
// objc reads every class of every image (mustReadClasses: "the image is for iOS simulator"), so a Settings start asks
// ~30 times before its first frame. Each time it walks the whole header list (~1300 images) calling libmacho's
// getsegmentdata four times per image: ~15 ms of guest code. getsegmentdata itself is quick as guest code (~100 ns; a
// native one was slower, the svc round trip being the larger part), so the whole lookup is native: the entry reads as
// "svc #kObjcHfaSvc" and the handler walks the same list in the same order with the same next step
// (getPreoptimizedHeaderRW: objc's preoptimized header table when the image info's flag 0x8 is set, else the
// header's own rw word at +0x18, low two bits masked) and getsegmentdata's rules (the "__TEXT" segment's slide, names
// compared over 16 bytes). An image's four segments are read once if its header is in the dyld cache's code (they cannot
// change), every time otherwise. A header that cannot be read hands the call back to Apple's code (the entry's
// "sub sp, sp, #0x40" is done for it). Found by code, with the addresses its adrp pairs load (iOS 26.5 and 27.2 have the
// same function). X86SIM_A64_OBJC_HFA=0 turns it off; the libobjc chunk of the AOT image is keyed by
// x86sim_a64_dyld_patches (dyldsim.cpp), so the image's old block goes when that is bumped.
namespace {
struct CodeWord { uint32_t v, mask; };
constexpr uint32_t kAdrpMask = 0x9f00001fu, kLdrMask = 0xffc003ffu, kBlMask = 0xfc000000u;
constexpr CodeWord kHfaCode[] = {
    {0xd10103ffu, ~0u}, {0xa90157f6u, ~0u}, {0xa9024ff4u, ~0u}, {0xa9037bfdu, ~0u}, {0x9100c3fdu, ~0u},
    {0x90000008u, kAdrpMask} /* adrp x8: FirstHeader */, {0xf9400113u, kLdrMask} /* ldr x19, [x8, #] */,
    {0xb4000013u, 0xff00001fu}, {0xaa0003f4u, ~0u}, {0x90000015u, kAdrpMask} /* adrp x21: segment names */,
    {0x910002b5u, kLdrMask} /* add x21, x21, # */, {0xd2800016u, ~0u}, {0xf90007ffu, ~0u}, {0xf9400268u, ~0u},
    {0xf8766aa1u, ~0u}, {0x8b130100u, ~0u}, {0x910023e2u, ~0u}, {0x94000000u, kBlMask} /* bl getsegmentdata */,
    {0xb40000c0u, ~0u}, {0xf94007e8u, ~0u}, {0x8b080008u, ~0u}, {0xeb00029fu, ~0u}, {0xfa482282u, ~0u},
    {0x54000183u, ~0u}, {0x910022d6u, ~0u}, {0xf10082dfu, ~0u}, {0x54fffe41u, ~0u}, {0xaa1303e0u, ~0u},
    {0x94000000u, kBlMask} /* bl getPreoptimizedHeaderRW */, {0x91006268u, ~0u}, {0xf100001fu, ~0u},
    {0x9a800108u, ~0u}, {0xf9400108u, ~0u}, {0xf27ef513u, ~0u}, {0x54fffd21u, ~0u},
};
constexpr CodeWord kRwCode[] = {
    {0xaa0003e8u, ~0u}, {0xf8408d09u, ~0u}, {0x8b080128u, ~0u}, {0x39401108u, ~0u}, {0x36180008u, 0xfff8001fu},
    {0x90000008u, kAdrpMask} /* adrp x8: the read-only header table */, {0xf9400109u, kLdrMask},
    {0x90000008u, kAdrpMask} /* adrp x8: the read-write one */, {0xf9400108u, kLdrMask}, {0xf100013fu, ~0u},
    {0xfa401904u, ~0u}, {0x54000001u, 0xff00001fu}, {0xd2800000u, ~0u}, {0xd65f03c0u, ~0u}, {0xb940052au, ~0u},
    {0xcb090009u, ~0u}, {0xd1002129u, ~0u}, {0x9aca0929u, ~0u}, {0x8b29cd08u, ~0u}, {0x91002100u, ~0u},
};
bool code_at(u64 a, const CodeWord *w, size_t n) {
    for (size_t i = 0; i < n; i++)
        if ((((const uint32_t *)a)[i] & w[i].mask) != w[i].v) return false;
    return true;
}
u64 adrp_page(u64 pc) {
    const uint32_t w = *(const uint32_t *)pc;
    const int64_t imm = (int64_t)((((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3)) << 43 >> 43;
    return (pc & ~0xfffull) + (imm << 12);
}
u64 ldr_off(u64 pc) { return ((*(const uint32_t *)pc >> 10) & 0xfff) * 8; }
u64 add_imm(u64 pc) {
    const uint32_t w = *(const uint32_t *)pc;
    return (u64)((w >> 10) & 0xfff) << ((w >> 22) & 1 ? 12 : 0);
}
u64 bl_target(u64 pc) { return pc + ((int64_t)(*(const uint32_t *)pc & 0x3ffffff) << 38 >> 36); }
struct Hfa { u64 entry = 0, first = 0, names = 0, ro = 0, rw = 0; };
Hfa g_hfa;
std::once_flag g_hfa_once;
void hfa_find() {  // libobjc's text is mapped: a block of it is being translated
    if (const char *e = getenv("X86SIM_A64_OBJC_HFA"); e && atoi(e) == 0) return;
    constexpr size_t n = sizeof kHfaCode / sizeof kHfaCode[0], m = sizeof kRwCode / sizeof kRwCode[0];
    u64 hit = 0;
    int hits = 0;
    for (u64 a = g_objc_text_lo; a && a + 4 * n <= g_objc_text_hi; a += 4)
        if (*(const uint32_t *)a == kHfaCode[0].v && code_at(a, kHfaCode, n)) hit = a, hits++;
    if (hits != 1) return;
    const u64 rw = bl_target(hit + 4 * 28);
    if (rw < g_objc_text_lo || rw + 4 * m > g_objc_text_hi || !code_at(rw, kRwCode, m)) return;
    g_hfa = {hit, adrp_page(hit + 0x14) + ldr_off(hit + 0x18), adrp_page(hit + 0x24) + add_imm(hit + 0x28),
             adrp_page(rw + 0x14) + ldr_off(rw + 0x18), adrp_page(rw + 0x1c) + ldr_off(rw + 0x20)};
}
// An image's four segments as getsegmentdata answers for the table's names: start (0: no such segment) and size
struct HfaSegs { u64 start[4], size[4]; };
bool hfa_segs(u64 mh, const char (*names)[16], HfaSegs &out) {
    LoadCommands c;
    if (!load_commands(mh, c)) return false;
    for (int k = 0; k < 4; k++) {
        u64 slide = 0;
        out.start[k] = out.size[k] = 0;
        for (uint32_t i = 0, off = 0; i < c.ncmds; i++) {
            if (off + 8 > c.size) return false;
            uint32_t cmd, csize;
            memcpy(&cmd, c.p + off, 4), memcpy(&csize, c.p + off + 4, 4);
            if (csize < 8 || csize > c.size - off) return false;
            if (cmd == 0x19) {
                if (csize < 0x48) return false;
                const char *seg = c.p + off + 8;
                u64 vm, vs;
                memcpy(&vm, seg + 0x10, 8), memcpy(&vs, seg + 0x18, 8);
                if (!memcmp(seg, "__TEXT", 7)) slide = mh - vm;  // strcmp(segname, "__TEXT")
                if (!strncmp(seg, names[k], 16)) { out.start[k] = vm + slide, out.size[k] = vs; break; }
            }
            off += csize;
        }
    }
    return true;
}
std::mutex g_hfa_mu;
std::unordered_map<u64, HfaSegs> g_hfa_segs;  // headers in the dyld cache's code
}  // namespace

bool objc_hfa_found() {
    std::call_once(g_hfa_once, hfa_find);
    static const bool ok = patch_found("libobjc _headerForAddress", g_hfa.entry != 0);
    return ok;
}

std::optional<u32> objc_hfa_read_code(u64 a) {
    if (a < g_objc_text_lo || a >= g_objc_text_hi) return std::nullopt;
    std::call_once(g_hfa_once, hfa_find);
    if (a != g_hfa.entry || !a) return std::nullopt;
    return 0xd4000001u | (kObjcHfaSvc << 5);
}

void objc_hfa_step(GuestThread &t) {
    static char names[4][16];
    static std::once_flag names_once;
    std::call_once(names_once, [] {
        for (int k = 0; k < 4; k++) {
            const u64 s = *(const u64 *)(g_hfa.names + 8 * k);
            for (int i = 0; i < 16 && (names[k][i] = *(const char *)(s + i)); i++) {}
        }
    });
    const u64 addr = t.x(0), ro = *(const u64 *)g_hfa.ro, rw = *(const u64 *)g_hfa.rw;
    std::lock_guard<std::mutex> lk(g_hfa_mu);
    u64 hi = *(const u64 *)g_hfa.first;
    while (hi) {
        const u64 mh = hi + *(const u64 *)hi;
        HfaSegs own, *s = &own;
        if (in_cache_text(mh, 0x20)) {
            auto it = g_hfa_segs.find(mh);
            if (it == g_hfa_segs.end()) {
                if (!hfa_segs(mh, names, own)) break;
                it = g_hfa_segs.emplace(mh, own).first;
            }
            s = &it->second;
        } else if (!hfa_segs(mh, names, own)) {
            break;
        }
        for (int k = 0; k < 4; k++)
            if (s->start[k] && addr >= s->start[k] && addr < s->start[k] + s->size[k]) {
                t.set_x(0, hi);
                t.jit->SetPC(t.x(30));
                return;
            }
        u64 next = hi + 0x18;  // getPreoptimizedHeaderRW, else the header's own rw word
        const u64 info = hi + 8 + *(const u64 *)(hi + 8);
        if ((*(const uint8_t *)(info + 4) & 8) && ro && rw) {
            const uint32_t entsize = *(const uint32_t *)(ro + 4);
            const u64 idx = entsize ? (hi - ro - 8) / entsize : 0;  // udiv by 0 is 0 on arm64
            next = rw + (int64_t)(int32_t)idx * 8 + 8;
        }
        hi = *(const u64 *)next & ~3ull;
    }
    if (!hi) {
        t.set_x(0, 0);
        t.jit->SetPC(t.x(30));
        return;
    }
    t.jit->SetSP(t.sp() - 0x40);  // a header it could not read: Apple's code from its second instruction
}

void native_objc_configure_jit(Dynarmic::A64::UserConfig &c) {
    if (!g_inline) return;
    c.inline_objc_msgsend = g_msgsend;
    c.inline_objc_uncached = g_uncached;
    c.inline_objc_tagged = g_tagged;
    // Perf 1f: the hit/miss counters were a `lock incq` on one shared word in every objc_msgSend, all threads (~3% of
    // a cold Settings launch on the instruction after it), for a debug line (native_objc_stats, X86SIM_A64_STATS).
    // X86SIM_A64_OBJC_COUNT=1 emits them again; the image is built without them, so only code translated live counts.
    if (getenv("X86SIM_A64_OBJC_COUNT") && atoi(getenv("X86SIM_A64_OBJC_COUNT")) == 1) {
        c.inline_objc_hit_counter = &fixed_data().objc_hits;
        c.inline_objc_miss_counter = &fixed_data().objc_misses;
    }
}

void native_objc_stats() {
    if (g_svc_native) {
        logf("native objc (svc): hits %llu misses %llu nils %llu tagged %llu",
             (unsigned long long)g_hits.load(), (unsigned long long)g_misses.load(),
             (unsigned long long)g_nils.load(), (unsigned long long)g_taggeds.load());
    } else if (g_inline) {
        logf("native objc (inline): hits %llu misses %llu msgsend %#lx",
             (unsigned long long)fixed_data().objc_hits, (unsigned long long)fixed_data().objc_misses,
             (unsigned long)g_msgsend);
    }
}

}  // namespace a64
