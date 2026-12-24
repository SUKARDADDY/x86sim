// libarm64jit, RAM 23: bytes that every process has alike, from files they share.
//
// Before the first guest initializer runs, libarm64jit has patched the dyld cache's code (libsystem_malloc, libobjc, ...:
// 22 pages) and dyld_sim has written the addresses of the libsystem stubs and of the inserted libraries into the cache's
// constants (27 to 34 pages) and into itself (12). Each such page became a private copy: 250 KB in every process, the same
// bytes in all of them, for these addresses are fixed (host.cpp stub_fixed_address). They go into a file in the JIT cache
// directory, and every process maps the file's pages over its own copies. They stay private mappings: a later write (dyld
// binds a constant of a library loaded later) copies the page as before.
//
// A file's name is a hash of its bytes, so whatever they depend on (runtime, translator, inserted libraries) gives another
// file. It is written under another name and renamed, never changed afterwards, and compared with this process's bytes
// before it is used.
// X86SIM_A64_PAGESHARE=0 turns it off. The other half of this file (RAM 25) has the thread variables' pages not written at all.
#include "a64.h"
#include "procmap_query.h"
#include <algorithm>
#include <cerrno>
#include <cstdlib>
#include <ctime>
#include <dirent.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/personality.h>
#include <sys/stat.h>
#include <unistd.h>

namespace a64 {

std::string unique_tmp_path(const std::string &base);  // jitcache.cpp

namespace {

struct Run { u64 a, b; int prot; };

// The private copies in the read-only file mappings of [lo, hi). Copies up to 64 KB apart make one run (a mapping each
// later), with the unchanged pages between them.
std::vector<Run> changed_runs(u64 lo, u64 hi) {
    std::vector<Run> runs;
    const int maps = open("/proc/self/maps", O_RDONLY | O_CLOEXEC), pm = open("/proc/self/pagemap", O_RDONLY | O_CLOEXEC);
    std::vector<PmRegion> v;
    for (u64 at = lo; maps >= 0 && pm >= 0 && at < hi;) {
        ProcmapQuery q = {};
        q.query_flags = kProcmapCoveringOrNextVma;
        q.query_addr = at;
        if (procmap_query(maps, q) != 0 || q.vma_start >= hi) break;  // no more, or an older kernel (nothing is shared)
        const u64 a = std::max<u64>(q.vma_start, lo), b = std::min<u64>(q.vma_end, hi);
        at = q.vma_end;
        if ((q.vma_flags & (kProcmapVmaReadable | kProcmapVmaWritable | kProcmapVmaShared)) != kProcmapVmaReadable || !q.inode) continue;
        if (!pagemap_scan(pm, a, b, kPageIsPresent | kPageIsFile, kPageIsFile, v)) break;  // present, not the file's
        const int prot = PROT_READ | (q.vma_flags & kProcmapVmaExecutable ? PROT_EXEC : 0);
        const size_t first = runs.size();
        for (const PmRegion &r : v) {
            if (runs.size() > first && r.start - runs.back().b <= 0x10000) runs.back().b = r.end;
            else runs.push_back({r.start, r.end, prot});
        }
    }
    if (maps >= 0) close(maps);
    if (pm >= 0) close(pm);
    return runs;
}

using Parts = std::vector<std::span<const uint8_t>>;

std::string content_key(const Parts &parts) {
    u64 h[2] = {0x9e3779b97f4a7c15ull, 0xc2b2ae3d27d4eb4full};
    for (const auto &p : parts)
        for (size_t k = 0; k + 8 <= p.size(); k += 8) {
            u64 w;
            memcpy(&w, &p[k], 8);
            h[0] = (h[0] ^ w) * 0x9fb21c651e98df25ull; h[0] ^= h[0] >> 32;
            h[1] = (h[1] + w) * 0xd6e8feb86659fd93ull; h[1] ^= h[1] >> 29;
        }
    char s[40];
    snprintf(s, sizeof s, "-%016llx%016llx", (unsigned long long)h[0], (unsigned long long)h[1]);
    return s;
}

// Files made more than two weeks ago go when a new one comes (another runtime's or translator's; a running process keeps
// its mapping, a later one makes the file again).
void drop_old(const std::string &dir) {
    DIR *d = opendir(dir.c_str());
    if (!d) return;
    while (const dirent *e = readdir(d)) {
        struct stat st;
        const std::string p = dir + "/" + e->d_name;
        if (e->d_name[0] != '.' && lstat(p.c_str(), &st) == 0 && S_ISREG(st.st_mode) && time(nullptr) - st.st_mtime > 14 * 86400) unlink(p.c_str());
    }
    closedir(d);
}

int open_same(const std::string &file, const Parts &parts) {
    const int fd = open(file.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    size_t size = 0;
    for (const auto &p : parts) size += p.size();
    struct stat st;
    void *const m = fstat(fd, &st) == 0 && (size_t)st.st_size == size ? mmap(nullptr, size, PROT_READ, MAP_SHARED, fd, 0) : MAP_FAILED;
    bool same = m != MAP_FAILED;
    if (same) {
        const uint8_t *at = (const uint8_t *)m;
        for (const auto &p : parts) { same = same && !memcmp(at, p.data(), p.size()); at += p.size(); }
        munmap(m, size);
    }
    if (same) return fd;
    close(fd);
    unlink(file.c_str());  // cut short by a crash of the host
    return -1;
}

}  // namespace

int content_file(const std::string &name, const Parts &parts) {
    static const bool off = getenv("X86SIM_A64_PAGESHARE") && atoi(getenv("X86SIM_A64_PAGESHARE")) == 0;
    const char *jc = getenv("X86SIM_A64_JITCACHE_DIR");
    // with ASLR (launchd_sim) the bytes hold addresses of one process alone
    if (off || !jc || jc[0] != '/' || !(personality(0xffffffff) & ADDR_NO_RANDOMIZE)) return -1;
    const std::string dir = std::string(jc) + "/patched", file = dir + "/" + name + content_key(parts);
    if (const int fd = open_same(file, parts); fd >= 0) return fd;
    mkdir(dir.c_str(), 0755);
    drop_old(dir);
    const std::string tmp = unique_tmp_path(file);
    const int fd = open(tmp.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0444);
    if (fd < 0) return -1;
    bool ok = true;
    for (const auto &p : parts) ok = ok && write(fd, p.data(), p.size()) == (ssize_t)p.size();
    ok = close(fd) == 0 && ok && rename(tmp.c_str(), file.c_str()) == 0;
    if (!ok) unlink(tmp.c_str());
    return ok ? open_same(file, parts) : -1;
}

// Called while this process has one guest thread and has run no initializer: nobody writes these pages meanwhile, and
// libarm64jit's own threads that patch or drop them take the two locks held here. A thread that reads a page while its
// mapping is replaced finds the same bytes in the new one.
void share_changed_pages(u64 lo, u64 hi) {
    if (lo >= hi) return;
    std::unique_lock prot(g_cache_prot_mu);
    std::lock_guard text(g_text_patch_mu);
    const std::vector<Run> runs = changed_runs(lo, hi);
    Parts parts;
    for (const Run &r : runs) parts.push_back({(const uint8_t *)r.a, r.b - r.a});
    const int fd = runs.empty() ? -1 : content_file("pages", parts);
    if (fd < 0) return;
    // a file system that refuses such a mapping (noexec) must do so before anything is replaced
    u64 off = 0;
    if (void *probe = mmap(nullptr, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, 0); probe != MAP_FAILED) {
        munmap(probe, 4096);
        for (const Run &r : runs) {
            if (mmap((void *)r.a, r.b - r.a, r.prot, MAP_PRIVATE | MAP_FIXED, fd, (off_t)off) == MAP_FAILED)
                die("page sharing: cannot map %#lx+%#lx: %s", (unsigned long)r.a, (unsigned long)(r.b - r.a), strerror(errno));
            off += r.b - r.a;
        }
    }
    close(fd);
    if (getenv("X86SIM_A64_STATS")) logf("page sharing: %lu KB of %#lx-%#lx in %zu runs", (unsigned long)(off >> 10), (unsigned long)lo, (unsigned long)hi, runs.size());
}

namespace {

// RAM 25: thread variables set up when a thread uses one.
//
// dyld gives every library's thread variables (24-byte descriptors in __thread_vars: function, key, offset, contents) their
// key when the process starts, used or not: a page written per library, 27 in the median process, 2330 on an idle phone,
// and nothing else is written on them. They get their file page back at once, in which a descriptor's function is libdyld's
// _tlv_bootstrap (Apple's ends the process: no descriptor is used before dyld was there). That function now is `svc` here,
// and runs on into _tlv_get_addr, which follows it: the handler writes the descriptors of that library again, as dyld had.
// Pages with other changes stay, and so do those of libraries loaded later. X86SIM_A64_TLV_LAZY=0 turns it off.
struct Tlv { u64 at, key_offset, contents; };
std::vector<Tlv> g_tlv;  // by address; complete before a second thread runs
u64 g_tlv_get;           // _tlv_get_addr

// A thread that reads a descriptor meanwhile has the old function (and comes here too) or the new one, whose words are there
// before it.
void h_tlv_bootstrap(GuestThread &t, u32) {
    auto it = std::upper_bound(g_tlv.begin(), g_tlv.end(), t.x(0), [](u64 a, const Tlv &v) { return a < v.at; });
    if (it == g_tlv.begin() || (--it)->at != t.x(0)) die("thread variable %#lx used before dyld set it up (lr %#lx)", (unsigned long)t.x(0), (unsigned long)t.x(30));
    auto lo = it, hi = it + 1;
    while (lo != g_tlv.begin() && lo[-1].at + 24 == lo->at) --lo;
    while (hi != g_tlv.end() && hi[-1].at + 24 == hi->at) ++hi;
    for (; lo != hi; ++lo) {
        auto *w = (std::atomic<u64> *)lo->at;
        w[1].store(lo->key_offset, std::memory_order_relaxed);
        w[2].store(lo->contents, std::memory_order_relaxed);
        w[0].store(g_tlv_get, std::memory_order_release);
    }
}

u64 g_tlv_boot;  // _tlv_bootstrap, 0 when libdyld's code is not what is expected

bool tlv_lazy() {
    static const bool on = !(getenv("X86SIM_A64_TLV_LAZY") && atoi(getenv("X86SIM_A64_TLV_LAZY")) == 0);
    return on;
}

// The private pages [s, e) of a cache mapping, whose bytes in the file are at `was`: collects the descriptors in them, and
// gives back the pages on which only descriptors changed (or nothing).
void revert_thread_variables(u64 s, u64 e, const u64 *was) {
    const u64 *const now = (const u64 *)s;
    const size_t n = (e - s) / 8, pages = n / 512;
    std::vector<bool> dvar(n), keep(pages);
    std::vector<Tlv> found;
    for (size_t i = 0; i + 2 < n; i++)
        if (was[i] == g_tlv_boot && now[i] == g_tlv_get) { found.push_back({s + i * 8, now[i + 1], now[i + 2]}); dvar[i] = dvar[i + 1] = dvar[i + 2] = true; }
    for (size_t p = 0; p < pages; p++) {
        for (size_t i = p * 512; i < (p + 1) * 512 && !keep[p]; i++) keep[p] = was[i] != now[i] && !dvar[i];
        // a descriptor whose function stays set needs its other words, on this page
        for (size_t i = p * 512 - 2; p && keep[p - 1] && i < p * 512; i++) if (was[i] == g_tlv_boot && now[i] == g_tlv_get) keep[p] = true;
    }
    for (const Tlv &v : found) if (!keep[(v.at - s) / 4096]) g_tlv.push_back(v);
    for (size_t p = 0; p < pages; p++) if (!keep[p]) madvise((void *)(s + p * 4096), 4096, MADV_DONTNEED);
}

}  // namespace

void tlv_prepare(const std::string &cache) {
    if (!tlv_lazy()) return;
    std::vector<u64> addrs;
    const auto names = cache_exports(cache, "/usr/lib/system/libdyld.dylib", &addrs, nullptr, nullptr, /*optional=*/true);
    const auto it = std::find(names.begin(), names.end(), "__tlv_bootstrap");
    if (it != names.end()) g_tlv_boot = addrs[it - names.begin()], g_tlv_get = g_tlv_boot + 8;
}

// _tlv_bootstrap's code; before share_changed_pages
void tlv_install(GuestThread &t) {
    // _tlv_bootstrap is `b <error>; nop`, _tlv_get_addr follows it: `ldr w16, [x0, #8]; mrs x17, tpidrro_el0`
    auto *const c = (uint32_t *)g_tlv_boot;
    if (!c || (c[0] >> 26) != 5 || c[1] != 0xd503201fu || c[2] != 0xb9400810u || c[3] != 0xd53bd071u) { g_tlv_boot = 0; return; }
    {
        std::lock_guard text(g_text_patch_mu);
        void *const page = (void *)(g_tlv_boot & ~0xfffull);
        if (mprotect(page, 4096, PROT_READ | PROT_WRITE | PROT_EXEC)) { g_tlv_boot = 0; return; }
        c[0] = 0xD4000001u | add_thunk("_tlv_bootstrap", h_tlv_bootstrap) << 5;  // svc, and on to the nop
        mprotect(page, 4096, PROT_READ | PROT_EXEC);
    }
    t.jit->InvalidateFunctionEntry(g_tlv_boot, 4);
}

// The cache's mappings in [lo, hi), when dyld has just set all variables up (libSystem's initializer calls dyld's, then
// ___pthread_late_init: handlers.cpp). The process still has one guest thread, which is in this call, so none is between
// reading a descriptor's function and its key.
void tlv_revert(u64 lo, u64 hi) {
    if (!g_tlv_boot || !g_tlv.empty() || live_guest_threads() != 1) return;
    std::unique_lock prot(g_cache_prot_mu);
    const int maps = open("/proc/self/maps", O_RDONLY | O_CLOEXEC), pm = open("/proc/self/pagemap", O_RDONLY | O_CLOEXEC);
    std::vector<PmRegion> v;
    static char name[4096];
    for (u64 at = lo; maps >= 0 && pm >= 0 && at < hi;) {
        ProcmapQuery q = {};
        q.query_flags = kProcmapCoveringOrNextVma;
        q.query_addr = at;
        q.vma_name_addr = (u64)name;
        q.vma_name_size = sizeof name;
        if (procmap_query(maps, q) != 0 || q.vma_start >= hi) break;
        at = q.vma_end;
        constexpr u64 kRw = kProcmapVmaReadable | kProcmapVmaWritable;
        if ((q.vma_flags & (kRw | kProcmapVmaShared)) != kRw || !q.inode || name[0] != '/') continue;
        if (!pagemap_scan(pm, q.vma_start, q.vma_end, kPageIsPresent | kPageIsFile, kPageIsFile, v)) break;
        const int fd = v.empty() ? -1 : open(name, O_RDONLY | O_CLOEXEC);
        struct stat st;
        // the mapping's own file, whole
        if (fd >= 0 && fstat(fd, &st) == 0 && st.st_ino == q.inode && (u64)st.st_size >= q.vma_offset + (q.vma_end - q.vma_start))
            if (void *f = mmap(nullptr, q.vma_end - q.vma_start, PROT_READ, MAP_SHARED, fd, (off_t)q.vma_offset); f != MAP_FAILED) {
                for (const PmRegion &r : v) revert_thread_variables(r.start, r.end, (const u64 *)((u64)f + (r.start - q.vma_start)));
                munmap(f, q.vma_end - q.vma_start);
            }
        if (fd >= 0) close(fd);
    }
    if (maps >= 0) close(maps);
    if (pm >= 0) close(pm);
    if (getenv("X86SIM_A64_STATS")) logf("thread variables: %zu set up on use", g_tlv.size());
}

}  // namespace a64
