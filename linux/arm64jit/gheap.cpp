// libarm64jit: the guest heap behind native malloc (malloc.cpp).
//
// Guest heap blocks must lie below 64 GB: arm64 iOS code packs pointers with flag bits above bit 36-47 (Swift and
// ObjC both do), and Darling's own malloc hands out 0x7f.. addresses. So this is a small native allocator over memory
// from reserve_aligned() (the guest-VM range [12 GB, 63 GB)):
// - small blocks (<= 32 KB): 40 size classes (16-byte steps to 128, then 4 per doubling), each class taking 64 KB
//   slabs; power-of-two classes are naturally aligned (blocks start at the slab's base), which
//   serves memalign up to 4 KB. Per-thread free-list caches, refilled from / flushed to the class's slabs.
// - large blocks: their own 16K-aligned mapping, sizes in a locked map.
// A slab table (one byte per 64 KB of the guest range) gives malloc_size in O(1). Pointers the heap does not own fall
// back to Darling's malloc (blocks that native code allocated and the guest frees).
// Speed 8: a scavenger thread (every 5 s) gives back (MADV_DONTNEED) the pages that only free blocks cover.
// X86SIM_A64_GHEAP_SCAVENGE=0 turns it off.
// RAM 26: classes take 64 KB from a chunk they share (they had 1 MB chunks, each in 2 MB of its own): the ~38 chunks of a
// small process needed 38 page tables, 152 KB for 2 MB of heap, now one or two.
// RAM 21: which blocks of a class are free is a bitmap per slab in host memory, not a list through the blocks: 40% of the
// heap of an idle phone's processes was free (122 of 302 MB). The list was handed out last in, first out, so the few blocks
// a process keeps were spread over all pages it ever used, and the scavenger sorted a class's list only when 256 KB of it
// were free, which a small process never has. Now refill takes free blocks from pages in use before untouched ones, the
// lowest address first, so the live blocks gather and the other pages empty; and a page without a live block goes back
// after two passes of the scavenger (5 to 10 s), whatever the amount.
// RAM 22: the blocks in the caches of threads that wait (24 MB on an idle phone, 40 with four apps) go back to the slabs.
// Only its owner touches a cache, without a lock (the guest-code fast paths), so the owner says when it does not: `parked`
// while it runs no guest code (outside GuestThread::call, and in the calls that wait: Thunk::waits). The scavenger empties a
// cache that was not used between two passes: it takes it (1 -> 2), and the owner waits in gheap_unpark() while it has it.
// Speed 13: zero on free, as Apple's libmalloc does for small blocks. A free small block is all zero except its 16-byte
// header (list link + free marker), which small_alloc clears, so every small allocation comes back zeroed (and calloc
// needs no memset). Code relies on it: assetsd's LEOTokenizerCreate ARC-stores into a fresh sqlite3_malloc(8) and
// released the stale free-list link it found there. X86SIM_A64_GHEAP_ZERO=0 turns it off.
// RAM 15 (zero pages): zeroing by memset kept every page of a free block resident, also pages its owner never
// touched: free blocks of the 5-32 KB classes were 21 of a phone's ~37 MB of resident all-zero memory at idle (thread
// caches and global lists hold them). A free block now gives its whole interior pages back (MADV_DONTNEED: they read
// as zero and fault in fresh when used again) and memsets only the partial pages at its ends.
// X86SIM_A64_GHEAP_RELEASE=<bytes> is the smallest page run given back (default 4096; 0: memset everything, as before).
// A large calloc no longer memsets: large blocks are fresh mappings (reserve_low maps them anew), already zero.
#include "a64.h"
#include <cerrno>
#include <cstdlib>
#include <sched.h>
#include <signal.h>
#include <atomic>
#include <mutex>
#include <thread>
#include <unistd.h>
#include <algorithm>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>
#include <sys/mman.h>

namespace a64 {

u64 reserve_aligned(u64 size, u64 mask);
void gheap_unpark();

namespace {

constexpr u64 kLo = 0x300000000ull, kHi = 0xFC0000000ull, kChunk = 1ull << 20, kSlab = 64ull << 10;
constexpr size_t kMaxSmall = 32768;
constexpr int kClasses = 40;
uint32_t g_class_size[kClasses + 1];
uint8_t g_class_of[kMaxSmall / 16 + 1];      // (size + 15) / 16 -> class
uint8_t g_slab_class[(1ull << 36) / kSlab];  // 0: not a slab; else class + 1. The guest-code paths index 64 GB from kLo.

struct FreeBlock { FreeBlock *next; u64 magic; };
// Freed small blocks carry a marker in their second word: a second free of the same block is reported (with the
// guest backtrace) and ignored instead of corrupting the free lists.
// The marker can also be data. The first 16 bytes of a free block (list link and marker) are readable guest memory,
// and a guest that reads a block just freed (Apple's allocator leaves zeros there) can copy them into a live block:
// a SwiftUI app on iOS 26.5, at every launch (ForEach over _VariadicView_Children: the 104-byte frame of the
// subscript's read coroutine got the first 16 bytes of a Swift object deallocated just before). Freeing that live
// block printed "gheap: double free" with a 128-frame backtrace and leaked it. A free block is zero after its header
// (zero on free, Speed 13), so a block with the marker and anything else in its body is live and is freed as usual
// (marked_free). The guest-code fast paths compare only the marker and leave a match to gh_free: they need no change.
constexpr u64 kFreeMagic = 0x5f2c8e1d0a7b4f63ull;
// 64 KB of one class. A page is `resident` from the first block handed out on it until the scavenger gives it back.
struct Slab {
    u64 base;
    uint32_t ord;           // its place in Global::slabs
    uint16_t blocks;        // whole blocks in it
    uint8_t cls;
    uint16_t avail = 0;     // pages where a free block starts
    uint16_t resident = 0;  // pages that may be in memory
    uint16_t aged = 0;      // pages without a live block at the last pass of the scavenger, and since
    uint16_t live[16] = {}; // blocks not free (in use, or in a thread's cache) that touch each page
    u64 bits[];             // free blocks
};
struct Global {
    std::mutex mu;
    std::vector<Slab *> slabs;                // in address order, but for a heap that wrapped around
    std::vector<u64> used_avail, new_avail;   // by Slab::ord: free blocks on resident pages / on others
    u64 nfree = 0;                            // free blocks in the slabs (memlog)
    bool idle_pages = false;                  // the scavenger has something to look at
};
[[clang::no_destroy]] Global g_global[kClasses];  // the scavenger still runs while the process exits
Slab *g_slab_of[(kHi - kLo) / kSlab];
std::mutex g_chunk_mu;                // after a class's lock
u64 g_chunk_next, g_chunk_end;        // the slabs of the current chunk that no class has yet
uint32_t g_recip[kClasses];  // 2^32 / size, rounded up: exact for the offsets of blocks in a slab
std::atomic<u64> g_released_bytes{0};  // given back so far
const bool g_zero = [] { const char *e = getenv("X86SIM_A64_GHEAP_ZERO"); return !(e && *e == '0'); }();
const u64 g_release_min = [] {
    const char *e = getenv("X86SIM_A64_GHEAP_RELEASE");
    return e && *e ? strtoull(e, nullptr, 0) : 4096ull;
}();

std::mutex g_large_mu;
std::unordered_map<u64, u64> g_large;  // address -> mapped size
u64 g_large_bytes;

struct Native {
    void (*free)(void *);
    size_t (*size)(const void *);
} d;

uint32_t g_limit[kClasses];  // limit_for(c), for the guest-code fast paths
u64 g_default_zone;          // malloc.cpp's guest-side default zone (Perf 17: malloc_default_zone / zone fast paths)
struct Cache {
    // Perf 16: the first fields are read and written by the guest-code malloc/calloc/free fast paths
    // (tests/arm64/guestmalloc/*.s; guest TSD slot kHeapTsdSlot points here): offsets fixed below.
    FreeBlock *head[kClasses] = {};
    uint32_t count[kClasses] = {};
    const uint8_t *class_of = g_class_of;
    const uint8_t *slab_class = g_slab_class;
    const uint32_t *class_size = g_class_size;
    const uint32_t *limit = g_limit;
    const u64 *default_zone = &g_default_zone;
    uint8_t fills[kClasses] = {};  // refills so far (the batch doubles from 1 block)
    std::atomic<uint8_t> parked{0};            // 0: its thread uses it, 1: it does not, 2: the scavenger has it
    std::atomic<uint32_t> uses{0};             // times it was unparked
    uint32_t seen = 0;                         // uses at the scavenger's last pass
    Cache *next = nullptr, **prev = nullptr;  // all thread caches (stats)
    Cache();
    ~Cache();
};
std::mutex g_caches_mu;
Cache *g_caches;
Cache::Cache() {
    std::lock_guard l(g_caches_mu);
    next = g_caches; prev = &g_caches;
    if (g_caches) g_caches->prev = &next;
    g_caches = this;
}
static_assert(offsetof(Cache, count) == 320 && offsetof(Cache, class_of) == 480 && offsetof(Cache, slab_class) == 488 &&
              offsetof(Cache, class_size) == 496 && offsetof(Cache, limit) == 504 && offsetof(Cache, default_zone) == 512,
              "guest-code malloc offsets");
thread_local Cache t_cache;
void start_scavenger();

uint32_t limit_for(int c) {  // cached blocks per class: about 32 KB, at least 2, at most 256
    // (Speed 8: was 64 KB / at least 8, so the 13 classes of 8-32 KB held up to 1.5 MB per thread)
    uint32_t n = 32768 / g_class_size[c];
    return n < 2 ? 2 : n > 256 ? 256 : n;
}

void init_classes() {
    int c = 0;
    for (uint32_t s = 16; s <= 128; s += 16) g_class_size[c++] = s;
    for (uint32_t base = 128; base < kMaxSmall; base *= 2)
        for (int k = 1; k <= 4; k++) g_class_size[c++] = base + base / 4 * k;
    if (c != kClasses) die("gheap: %d classes", c);
    for (int k = 0; k < kClasses; k++) g_limit[k] = limit_for(k), g_recip[k] = (uint32_t)((1ull << 32) / g_class_size[k] + 1);
    for (size_t q = 0, k = 0; q <= kMaxSmall / 16; q++) {
        while (g_class_size[k] < q * 16) k++;
        g_class_of[q] = (uint8_t)k;
    }
}
struct Init { Init() { init_classes(); } } g_init;

inline void set_ord(std::vector<u64> &v, uint32_t ord, bool on) {
    if (on) v[ord / 64] |= 1ull << ord % 64; else v[ord / 64] &= ~(1ull << ord % 64);
}
inline void note_avail(Global &g, const Slab &s) {
    set_ord(g.used_avail, s.ord, s.avail & s.resident); set_ord(g.new_avail, s.ord, s.avail & ~s.resident);
}
u64 slab_memory(int c) {
    std::lock_guard l(g_chunk_mu);
    if (g_chunk_next == g_chunk_end) {
        u64 a = reserve_aligned(kChunk, kSlab - 1);
        if (!a || mprotect((void *)a, kChunk, PROT_READ | PROT_WRITE)) {
            logf("gheap: no chunk for class %d (reserve %#lx, errno %d)", c, (unsigned long)a, errno);
            return 0;
        }
        g_chunk_next = a; g_chunk_end = a + kChunk;
        start_scavenger();
    }
    return std::exchange(g_chunk_next, g_chunk_next + kSlab);
}
Slab *new_slab(int c) {
    Global &g = g_global[c];
    const u64 base = slab_memory(c);
    if (!base) return nullptr;
    const uint32_t n = kSlab / g_class_size[c], words = (n + 63) / 64;
    auto *s = new (malloc(sizeof(Slab) + words * 8)) Slab{base, (uint32_t)g.slabs.size(), (uint16_t)n, (uint8_t)c};
    for (uint32_t w = 0; w < words; w++) s->bits[w] = w < n / 64 ? ~0ull : (1ull << n % 64) - 1;
    for (uint32_t k = 0; k < n; k++) s->avail |= 1u << (k * g_class_size[c] >> 12);
    g_slab_of[(base - kLo) / kSlab] = s;
    g_slab_class[(base - kLo) / kSlab] = (uint8_t)(c + 1);
    g.slabs.push_back(s); g.nfree += n;
    if (g.used_avail.size() * 64 < g.slabs.size()) g.used_avail.push_back(0), g.new_avail.push_back(0);
    note_avail(g, *s);
    return s;
}
// Up to `want` free blocks of one page of s, the lowest first, onto head.
uint32_t take(Global &g, Slab &s, uint32_t page, uint32_t want, FreeBlock *&head) {
    const uint32_t sz = g_class_size[s.cls], end = std::min<uint32_t>(s.blocks, ((page + 1) * 4096 + sz - 1) / sz);
    uint32_t n = 0, k = (page * 4096 + sz - 1) / sz;
    while (k < end) {
        u64 w = s.bits[k / 64] >> k % 64;
        if (!w) { k = (k | 63) + 1; continue; }
        k += __builtin_ctzll(w);
        if (k >= end) break;
        if (n == want) { note_avail(g, s); return n; }  // more is left on this page
        s.bits[k / 64] &= ~(1ull << k % 64);
        for (uint32_t p = k * sz >> 12; p <= (k * sz + sz - 1) >> 12; p++) { s.live[p]++; s.resident |= 1u << p; s.aged &= ~(1u << p); }
        auto *b = (FreeBlock *)(s.base + k * sz); b->next = head; head = b;
        n++; k++;
    }
    s.avail &= ~(1u << page);
    note_avail(g, s);
    return n;
}
FreeBlock *refill(int c, uint32_t want, uint32_t *got) {
    Global &g = g_global[c];
    std::lock_guard l(g.mu);
    FreeBlock *head = nullptr; uint32_t n = 0;
    for (const bool used : {true, false}) {
        auto &v = used ? g.used_avail : g.new_avail;
        for (size_t w = 0; w < v.size() && n < want; w++)
            while (v[w] && n < want) {
                Slab &s = *g.slabs[w * 64 + __builtin_ctzll(v[w])];
                n += take(g, s, __builtin_ctz(used ? s.avail & s.resident : s.avail & ~s.resident), want - n, head);
            }
    }
    while (n < want) {
        Slab *s = new_slab(c);
        if (!s) break;
        while (s->avail && n < want) n += take(g, *s, __builtin_ctz(s->avail), want - n, head);
    }
    g.nfree -= n;
    *got = n;
    return head;
}
void flush(Cache &tc, int c, uint32_t keep) {
    if (tc.count[c] <= keep) return;
    Global &g = g_global[c];
    const uint32_t sz = g_class_size[c];
    std::lock_guard l(g.mu);
    while (tc.count[c] > keep) {
        FreeBlock *b = tc.head[c]; tc.head[c] = b->next; tc.count[c]--;
        const uint32_t off = (u64)b & (kSlab - 1), k = (u64)off * g_recip[c] >> 32;
        Slab *s = g_slab_of[((u64)b - kLo) / kSlab];
        if (!s || k * sz != off || k >= s->blocks || s->bits[k / 64] >> k % 64 & 1) {
            logf("gheap: %p on a free list is not a used block of class %u (ignored)", (void *)b, sz);
            continue;
        }
        s->bits[k / 64] |= 1ull << k % 64; g.nfree++;
        for (uint32_t p = off >> 12; p <= (off + sz - 1) >> 12; p++) if (!--s->live[p]) g.idle_pages = true;
        if (!(s->avail >> (off >> 12) & 1)) { s->avail |= 1u << (off >> 12); note_avail(g, *s); }
    }
}
Cache::~Cache() {
    gheap_unpark();
    for (int c = 0; c < kClasses; c++) flush(*this, c, 0);
    std::lock_guard l(g_caches_mu);
    *prev = next;
    if (next) next->prev = prev;
}

// Gives back the pages of class c without a live block that had none at the last pass either (all: any without one).
// A free block's memory is zero but for its header, which small_alloc clears: a page that comes back all zero is as good.
u64 scavenge(int c, bool all = false) {
    Global &g = g_global[c];
    std::lock_guard l(g.mu);
    if (!g.idle_pages) return 0;
    g.idle_pages = false;
    u64 sum = 0;
    for (Slab *s : g.slabs) {
        uint32_t idle = 0;
        for (uint32_t m = s->resident; m; m &= m - 1) if (!s->live[__builtin_ctz(m)]) idle |= m & -m;
        const uint32_t go = all ? idle : idle & s->aged;
        s->aged = idle & ~go;
        if (s->aged) g.idle_pages = true;
        for (uint32_t m = go; m;) {
            const uint32_t p = __builtin_ctz(m), n = __builtin_ctz(~(m >> p));
            madvise((void *)(s->base + p * 4096ull), n * 4096ull, MADV_DONTNEED);
            sum += n * 4096ull; m &= ~(((1u << n) - 1) << p);
        }
        if (go) { s->resident &= ~go; note_avail(g, *s); }
    }
    g_released_bytes += sum;
    return sum;
}
// Empties the caches of threads that have not run guest code since the last pass
void flush_parked() {
    std::lock_guard l(g_caches_mu);  // no cache goes away meanwhile
    for (Cache *k = g_caches; k; k = k->next) {
        const uint32_t uses = k->uses.load(std::memory_order_relaxed);
        if (uses != k->seen) { k->seen = uses; continue; }
        uint8_t parked = 1;
        if (!k->parked.compare_exchange_strong(parked, 2, std::memory_order_acquire)) continue;
        for (int c = 0; c < kClasses; c++) flush(*k, c, 0);
        k->parked.store(1, std::memory_order_release);
    }
}
void start_scavenger() {
    static std::once_flag once;
    std::call_once(once, [] {
        if (const char *e = getenv("X86SIM_A64_GHEAP_SCAVENGE"); e && *e == '0') return;
        helper_job(5e3, [] { flush_parked(); for (int c = 0; c < kClasses; c++) scavenge(c); return 5e3; });
    });
}

// Zero on free (Speed 13) without keeping pages resident (RAM 15): the whole pages past the header are dropped
// (zero-fill on the next touch), the partial pages at both ends memset. The header page is always memset: the free
// marker and list link are written right after.
inline void zero_block(u64 p, u64 sz) {
    const u64 ps = (p + sizeof(FreeBlock) + 0xfff) & ~0xfffull, pe = (p + sz) & ~0xfffull;
    if (!g_release_min || pe < ps + g_release_min || madvise((void *)ps, pe - ps, MADV_DONTNEED)) {
        memset((void *)p, 0, sz);
        return;
    }
    memset((void *)p, 0, ps - p);
    if (p + sz > pe) memset((void *)pe, 0, p + sz - pe);
}

inline int class_of_ptr(u64 p) {
    if (p < kLo || p >= kHi) return -1;
    return (int)g_slab_class[(p - kLo) / kSlab] - 1;
}

void *small_alloc(int c) {
    Cache &tc = t_cache;
    if (__builtin_expect(tc.parked.load(std::memory_order_relaxed), 0)) gheap_unpark();  // native code outside a call()
    FreeBlock *b = tc.head[c];
    if (__builtin_expect(!b, 0)) {
        uint32_t got;
        // Speed 10: the batch starts at one block and doubles per refill up to about 16 KB (it was always ~16 KB:
        // a thread that used a class once kept the rest touched and idle, up to 64 KB for the 32 KB class)
        const uint32_t full = limit_for(c) / 2 + 1, want = std::min<uint32_t>(full, 1u << tc.fills[c]);
        if (want < full) tc.fills[c]++;
        b = refill(c, want, &got);
        if (!b) return nullptr;
        tc.head[c] = b; tc.count[c] = got;
    }
    tc.head[c] = b->next; tc.count[c]--;
    b->next = nullptr; b->magic = 0;
    return b;
}
void *large_alloc(size_t size, size_t align) {
    u64 len = (size + 0x3fff) & ~0x3fffull;
    u64 a = reserve_aligned(len, align > 0x4000 ? align - 1 : 0);
    if (!a || mprotect((void *)a, len, PROT_READ | PROT_WRITE)) {
        logf("gheap: large allocation of %zu bytes (align %zu) failed (reserve %#lx, errno %d)", size, align, (unsigned long)a, errno);
        return nullptr;
    }
    std::lock_guard l(g_large_mu);
    g_large[a] = len; g_large_bytes += len;
    return (void *)a;
}

}  // namespace

void gheap_set_native(void (*nfree)(void *), size_t (*nsize)(const void *)) { d.free = nfree; d.size = nsize; }

void *gheap_thread_cache() { return &t_cache; }
void gheap_park() { t_cache.parked.store(1, std::memory_order_release); }
void gheap_unpark() {
    Cache &tc = t_cache;
    if (!tc.parked.load(std::memory_order_relaxed)) return;
    for (uint8_t e = 1; !tc.parked.compare_exchange_weak(e, 0, std::memory_order_acquire); e = 1) sched_yield();
    tc.uses.store(tc.uses.load(std::memory_order_relaxed) + 1, std::memory_order_relaxed);
}
bool gheap_zeroes() { return g_zero; }
void gheap_set_default_zone(u64 z) { g_default_zone = z; }

size_t gh_size(const void *p) {
    int c = class_of_ptr((u64)p);
    if (c >= 0) return g_class_size[c];
    if ((u64)p >= kLo && (u64)p < kHi) {
        std::lock_guard l(g_large_mu);
        auto it = g_large.find((u64)p);
        if (it != g_large.end()) return it->second;
        return 0;
    }
    return p && d.size ? d.size(p) : 0;
}

void *gh_memalign(size_t align, size_t size) {
    if (!size) size = 1;
    if (align <= 16) {
        if (size <= kMaxSmall) return small_alloc(g_class_of[(size + 15) >> 4]);
        return large_alloc(size, 0);
    }
    if (align <= 4096 && size <= kMaxSmall) {
        size_t s = size > align ? size : align;
        size_t p2 = 1; while (p2 < s) p2 <<= 1;
        if (p2 <= kMaxSmall) return small_alloc(g_class_of[p2 >> 4]);
    }
    return large_alloc(size, align);
}
void *gh_malloc(size_t size) {
    if (__builtin_expect(size <= kMaxSmall, 1)) return small_alloc(g_class_of[(size + 15) >> 4]);
    return large_alloc(size, 0);
}
void *gh_calloc(size_t n, size_t s) {
    size_t t;
    if (__builtin_mul_overflow(n, s, &t)) return nullptr;
    void *p = gh_malloc(t);
    // small blocks are zero already (zero on free); large ones are fresh anonymous mappings (large_alloc)
    if (p && !g_zero && t <= kMaxSmall) memset(p, 0, t);
    return p;
}
// Whether the small block p (class c), whose second word is the free marker, is a free block: its body is zero
// (zero on free). Without zero on free (X86SIM_A64_GHEAP_ZERO=0) there is no telling, and the marker decides.
static bool marked_free(const void *p, int c) {
    if (!g_zero) return true;
    const u64 *w = (const u64 *)p;
    for (uint32_t k = 2; k < g_class_size[c] / 8; k++)
        if (w[k]) return false;
    return true;
}
void gh_free(void *p) {
    if (!p) return;
    int c = class_of_ptr((u64)p);
    if (__builtin_expect(c >= 0, 1)) {
        Cache &tc = t_cache;
        if (__builtin_expect(tc.parked.load(std::memory_order_relaxed), 0)) gheap_unpark();
        auto *b = (FreeBlock *)p;
        if (__builtin_expect(b->magic == kFreeMagic, 0) && marked_free(p, c)) {
            static std::atomic<int> reported{0};
            if (reported++ < 20) {
                logf("gheap: double free of %p (class size %u)", p, g_class_size[c]);
                if (GuestThread *t = GuestThread::current()) guest_backtrace(*t);
            }
            return;
        }
        if (g_zero) zero_block((u64)p, g_class_size[c]);
        b->magic = kFreeMagic;
        b->next = tc.head[c]; tc.head[c] = b;
        if (++tc.count[c] > limit_for(c)) flush(tc, c, limit_for(c) / 2);
        return;
    }
    if ((u64)p >= kLo && (u64)p < kHi) {
        u64 len = 0;
        {
            std::lock_guard l(g_large_mu);
            auto it = g_large.find((u64)p);
            if (it != g_large.end()) { len = it->second; g_large.erase(it); g_large_bytes -= len; }
        }
        if (len) munmap(p, len);
        else logf("gheap: free(%p): not a heap block (ignored)", p);
        return;
    }
    if (d.size && d.size(p)) { d.free(p); return; }
    static int warned;
    if (!warned++) logf("gheap: free(%p): not a heap block (ignored)", p);
}
void *gh_realloc(void *p, size_t size) {
    if (!p) return gh_malloc(size);
    size_t old = gh_size(p);
    if (old >= size && (old <= kMaxSmall || size > kMaxSmall) && size + 4096 > old / 2) return p;
    void *q = gh_malloc(size);
    if (!q) return nullptr;
    memcpy(q, p, old < size ? old : size);
    gh_free(p);
    return q;
}
// x86Sim (2026-11-13): fork() safety. libSystem's fork() calls _malloc_fork_prepare / _parent / _child around the
// syscall (malloc.cpp maps them here). These locks were not held across it: a fork while another thread was inside
// the guest heap left its lock held in the child, whose next malloc waited forever (tests/arm64/forkstress.c: 3 of 200
// forks hung in an app). Every heap lock is taken in one order before the fork and released on both sides after.
void gheap_fork_lock() {
    g_caches_mu.lock();
    for (int c = 0; c < kClasses; c++) g_global[c].mu.lock();
    g_chunk_mu.lock();
    g_large_mu.lock();
}
void gheap_fork_unlock() {
    g_large_mu.unlock();
    g_chunk_mu.unlock();
    for (int c = kClasses - 1; c >= 0; c--) g_global[c].mu.unlock();
    g_caches_mu.unlock();
}

// memlog line: slabs taken / free blocks in their slabs (thread caches not counted) / large blocks, MB
void gheap_stats() {
    u64 slabs = 0, freeb = 0; std::string top;
    std::vector<std::pair<u64, int>> v;
    for (int c = 0; c < kClasses; c++) {
        std::lock_guard l(g_global[c].mu);
        slabs += g_global[c].slabs.size(); freeb += g_global[c].nfree * g_class_size[c];
        if (!g_global[c].slabs.empty()) v.push_back({g_global[c].slabs.size(), c});
    }
    std::sort(v.rbegin(), v.rend());
    for (size_t k = 0; k < v.size() && k < 8; k++) {
        const Global &g = g_global[v[k].second];
        char b[64]; snprintf(b, sizeof b, " %u:%.1f/%.1f", g_class_size[v[k].second], g.slabs.size() / 16.0, g.nfree * g_class_size[v[k].second] / 1048576.0);
        top += b;
    }
    u64 lb, ln, cached = 0; int nc = 0;
    { std::lock_guard l(g_large_mu); lb = g_large_bytes; ln = g_large.size(); }
    {
        std::lock_guard l(g_caches_mu);
        for (Cache *k = g_caches; k; k = k->next, nc++)
            for (int c = 0; c < kClasses; c++) cached += (u64)k->count[c] * g_class_size[c];
    }
    logf("memlog: gheap small %.1f MB in slabs, %.1f MB free (%.1f MB given back so far), %.1f MB in %d thread caches; "
         "large %.1f MB in %lu; classes size:MB/freeMB%s", slabs / 16.0, freeb / 1048576.0,
         g_released_bytes.load() / 1048576.0, cached / 1048576.0, nc, lb / 1048576.0, (unsigned long)ln, top.c_str());
}
// malloc_zone_pressure_relief: this thread's cached blocks and every page without a live block, now
size_t gheap_relief() {
    u64 sum = 0;
    gheap_unpark();
    for (int c = 0; c < kClasses; c++) { flush(t_cache, c, 0); sum += scavenge(c, true); }
    return sum;
}
size_t gh_good_size(size_t size) {
    if (size <= kMaxSmall) return g_class_size[g_class_of[(size + 15) >> 4]];
    return (size + 0x3fff) & ~0x3fffull;
}

}  // namespace a64
