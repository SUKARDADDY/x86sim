// libarm64jit: an index for libobjc's search through a class's method lists.
//
// getMethodNoSuper_nolock(cls, sel) searches a class's method lists one after the other. A class of the dyld cache has them
// prepared (relative_list_list); as soon as an image outside the cache attaches a category to it, libobjc makes an array of
// all its lists, 30 to 100 for NSObject, UIView and their like, and every lookup that comes there and finds nothing (a
// cache miss of any class, respondsToSelector:) does a binary search in each of them: 170 ms of a cold Settings launch's
// main thread (2.7 s), most of it waiting for memory.
//
// The loop's "mov x10, #0" (the first list to look in) is read by the JIT as "svc #kObjcListsSvc" (MemoryReadCode, as in
// swiftconf.cpp; guest memory is not written, and the block, a host call, is not in the AOT image). For an array of
// kMinLists lists or more the step answers with the first list that has the selector, from an index, or with the last
// list when none has: the guest's own search goes on from there, so what it returns is its own. An index belongs to
// the exact contents of the array (compared at every lookup): a list, once attached, keeps its names. The caller holds
// libobjc's runtime lock.
// X86SIM_A64_OBJC_INDEX=0 turns it off, =2 (debug) also walks the lists and logs an answer that comes too late.
#include "a64.h"
#include <atomic>
#include <cstdlib>
#include <cstring>
#include <iterator>
#include <mutex>
#include <unordered_map>
#include <vector>

namespace a64 {
namespace {
struct Word { u32 v, mask; };
// from "ldr w9, [x0], #8" (x0: the array, its count first) to the loop's first test; addresses masked
constexpr Word kLoop[] = {
    {0xb8408409, ~0u}, {0x34000009, 0xff00001f}, {0xd280000a, ~0u} /* the site */, {0x90000008, 0x9f00001f}, {0xf940010b, 0xffc003ff},
    {0x90000008, 0x9f00001f}, {0xf940010c, 0xffc003ff}, {0xeb01017f, ~0u}, {0xfa419180, ~0u}, {0x1a9f97ed, ~0u},
    {0x90000008, 0x9f00001f}, {0x9100010e, 0xffc003ff}, {0xcb0e002f, ~0u}, {0x52800070, ~0u}, {0x52800311, ~0u}, {0x52800182, ~0u},
    {0xf86a7808, ~0u}, {0xb9400104, ~0u}, {0x0a240205, ~0u}, {0x927e3483, ~0u}, {0x7100009f, ~0u}, {0x1a91b046, ~0u},
    {0x710000bf, ~0u}, {0x7a460060, ~0u},
};
constexpr int kSite = 2;
constexpr u32 kMinLists = 4, kMaxLists = 1023;
const int g_mode = getenv("X86SIM_A64_OBJC_INDEX") ? atoi(getenv("X86SIM_A64_OBJC_INDEX")) : 1;
std::atomic<u64> g_site{0};
u64 g_sel_lo = 0, g_sel_hi = 0, g_sel_base = 0;  // the cache's selectors; its lists give a name as an offset from the base

bool is_site(u64 a) {
    if ((a & 3) || !in_cache_text(a - 4 * kSite, 4 * std::size(kLoop))) return false;
    const u32 *w = (const u32 *)(a - 4 * kSite);
    for (size_t i = 0; i < std::size(kLoop); i++)
        if ((w[i] & kLoop[i].mask) != kLoop[i].v) return false;
    return true;
}
u64 adrp(u64 at) {
    const u32 w = *(const u32 *)at;
    return (at & ~0xfffull) + ((u64)((int64_t)((u64)(w >> 5 & 0x7ffff) << 45 | (u64)(w >> 29 & 3) << 43) >> 31) & ~0xfffull);
}
u32 imm12(u64 at) { return *(const u32 *)at >> 10 & 0xfff; }

// f(name) for each method of a list until it returns true
template <typename F> bool each_name(u64 list, F f) {
    const u32 flags = *(const u32 *)list, n = *(const u32 *)(list + 4), size = flags & 0xfffc;
    u64 e = (list + 8) & ~3ull;
    const bool small = flags >> 31, direct = small && g_sel_lo <= list && list < g_sel_hi;
    for (u32 i = 0; i < n; i++, e += size) {
        const u64 name = !small ? *(const u64 *)e : direct ? g_sel_base + (int64_t)*(const int32_t *)e : *(const u64 *)(e + (int64_t)*(const int32_t *)e);
        if (f(name)) return true;
    }
    return false;
}
// The lists are numbered from the end of the array: libobjc puts new ones in front (attachLists), into a new array.
struct Index {
    std::vector<u64> lists;  // the array it was made for
    // 0: free, else 22 bits of a selector's hash and the number of its first list + 1. Two selectors with the same bits
    // share the earlier list: the guest's search goes on from there
    std::vector<u32> slots;
    size_t used = 0;
    static u32 tag(u64 sel) { return (u32)(sel * 0x9E3779B97F4A7C15ull >> 32) & ~kMaxLists; }
    u32 &slot(u32 tag) {
        size_t h = (tag >> 10) & (slots.size() - 1);
        while (slots[h] && (slots[h] & ~kMaxLists) != tag) h = (h + 1) & (slots.size() - 1);
        return slots[h];
    }
    void grow(size_t names) {
        size_t cap = slots.empty() ? 64 : slots.size();
        while (cap < (used + names) * 3 / 2) cap *= 2;
        if (cap == slots.size()) return;
        std::vector<u32> old(cap, 0);
        old.swap(slots);
        for (const u32 e : old) if (e) slot(e & ~kMaxLists) = e;
    }
    // for the n lists at `at`, of which it has the last ones already or nothing usable
    void update(const u64 *at, size_t n) {
        const size_t had = lists.size();
        const bool more = had && had < n && !memcmp(lists.data(), at + (n - had), 8 * had);
        if (!more) slots.clear(), used = 0;
        lists.assign(at, at + n);
        for (size_t k = more ? had : 0; k < n; k++) {
            const u64 list = at[n - 1 - k];
            grow(*(const u32 *)(list + 4));
            each_name(list, [&](u64 sel) {
                u32 &e = slot(tag(sel));
                used += !e;
                e = tag(sel) | (u32)(k + 1);  // it comes before those already in
                return false;
            });
        }
    }
    u32 find(u64 sel) {  // the last list if none has it
        const u32 e = slot(tag(sel)) & kMaxLists;
        return e ? (u32)lists.size() - e : (u32)lists.size() - 1;
    }
};
std::mutex g_mu;
std::unordered_map<u64, Index> g_index;  // by the array's last list, which is the class's own
}  // namespace

std::optional<u32> objc_lists_read_code(u64 a) {
    const u64 known = g_site.load(std::memory_order_acquire);
    if (!g_mode || (known ? a != known : !is_site(a))) return std::nullopt;
    if (!known) {
        const u64 f = a - 4 * kSite;
        std::lock_guard<std::mutex> l(g_mu);
        g_sel_base = adrp(f + 4 * 10) + imm12(f + 4 * 11);
        g_site.store(a, std::memory_order_release);
    }
    return 0xd4000001u | (kObjcListsSvc << 5);
}

// x0: the array's lists, w9: how many, x1: the selector. Sets x10, the list to begin with.
void objc_lists_step(GuestThread &t, u64 site) {
    const u64 at = t.x(0), sel = t.x(1);
    const u32 n = (u32)t.x(9);
    u32 first = 0;
    if (n >= kMinLists && n <= kMaxLists && sel) {
        std::lock_guard<std::mutex> l(g_mu);
        if (g_sel_lo == 0) {  // set by libobjc before it searches anything
            const u64 f = site - 4 * kSite;
            g_sel_lo = *(const u64 *)(adrp(f + 4 * 3) + 8 * imm12(f + 4 * 4)), g_sel_hi = *(const u64 *)(adrp(f + 4 * 5) + 8 * imm12(f + 4 * 6));
        }
        if (g_index.size() > 4096) g_index.clear();
        const u64 *const lists = (const u64 *)at;
        Index &x = g_index[lists[n - 1]];
        if (x.lists.size() != n || memcmp(x.lists.data(), lists, 8 * (size_t)n)) x.update(lists, n);
        first = x.find(sel);
        if (g_mode == 2) {
            u32 w = 0;
            while (w < n && !each_name(lists[w], [&](u64 s) { return s == sel; })) w++;
            if (first > w) logf("objc index: list %u, walk %u of %u for %s", first, w, n, (const char *)sel);
        }
    }
    t.set_x(10, first);
}

}  // namespace a64
