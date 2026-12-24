// One copy of the start-up pages that are the same in every process.
//
// Before any guest code runs, a process has loaded mldr, glibc, Darling's dyld and ~45 of its dylibs, this library and
// dyld_sim. Their data segments are relocated, bound and initialized (Objective-C classes set up, tables filled) in every
// process on its own: ~1 MB of private memory each, and with address space randomization off (host.cpp: launchd_sim)
// nearly every byte of it is the same in all of them. macOS shares it through the dyld shared cache of the system's
// libraries. Here the phone's first process writes those segments as they are now to a file, and every process, that one
// too, puts a private mapping of the file in the place of its own segment: the bytes stay, the memory is the page
// cache's, and a page that is written later is copied again, by the kernel.
//
// Why this is safe:
//   - Nothing of the file is taken on trust. The replacement is made beside the segment, compared with it page by page
//     and given the process's own bytes where they differ, before it goes in. A stale or foreign file costs its use, not
//     correctness. It is written under another name and linked into place, whole; nobody writes to it again.
//   - The process has one thread here (checked), all signals are blocked, and mremap swaps the mappings in one step.
//     Between the comparison and the swap nothing writes to the segment: this code keeps its state on the stack and
//     makes plain system calls.
//   - Only private mappings that are not executable, of the native side (above the guest's range), arm64host and dyld_sim.
//
// share_const_pages does the same later on for what is read-only in the guest: the dyld cache's __TEXT that this library
// patches, the cache's __DATA_CONST that dyld_sim binds to the stub dylibs and the inserted libraries, and those
// libraries' own (~190 KB in every process). Other threads run then, and may read these pages, but not write them:
//   - A patch of code holds g_text_patch_mu, and a write to the others needs a change of protection first, which holds
//     g_cache_prot_mu shared (as for the file pages' trim, host.cpp). Both are held here from before the comparison until
//     after the swap, which is one step for the readers too.
// X86SIM_A64_SHARE_START=0 turns both off.
#include "a64.h"
#include "procmap_query.h"
#include <algorithm>
#include <cerrno>
#include <csignal>
#include <cstdlib>
#include <dirent.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/personality.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

namespace a64 {
std::string unique_tmp_path(const std::string &base);  // jitcache.cpp

namespace {
constexpr u64 kPage = 4096, kNativeLo = 0x500000000000ull;
constexpr u64 kMagic = 0x3130737472617473ull;  // "startp01"
constexpr int kMaxVmas = 1024, kMaxSegs = 160;
constexpr u32 kMaxPages = 16384;  // of one mapping, and of all segments together
// Room for inserted libraries, between the top of Linux's own placement (without randomization) and the stack
constexpr u64 kInsertedLo = 0x7ffff8000000ull, kInsertedHi = kInsertedLo + 2 * kInsertedSlot;
constexpr u64 kGap = 32;          // untouched pages between two touched ones that still make one segment

struct Vma { u64 lo, hi; int prot; bool file; };
struct Seg { u64 lo, pages, off; int prot; u32 first; };  // off: in the file; first: index of its first page's flag
struct Head {
    u64 magic, segs, flags_off, size;
    Seg seg[kMaxSegs];
};
struct Maps { int n; Vma v[kMaxVmas]; };

// Plain system calls: no errno, no cancellation points, nothing that touches a data segment.
inline long sys(long n, long a = 0, long b = 0, long c = 0, long d = 0, long e = 0, long f = 0) {
    register long r10 asm("r10") = d, r8 asm("r8") = e, r9 asm("r9") = f;
    long r;
    asm volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9) : "rcx", "r11", "memory");
    return r;
}
inline bool failed(long r) { return (unsigned long)r > -4096ul; }

// The mappings to share. At the start: private, readable, not executable ones of files, and unnamed memory that starts
// where a file's writable mapping ends (its zero-filled data). Else (consts) the guest's read-only ones, see above.
void read_maps(Maps &m, bool consts) {
    m.n = 0;
    FILE *f = fopen("/proc/self/maps", "re");
    if (!f) return;
    char *line = nullptr;
    size_t cap = 0;
    u64 file_end = 0;  // end of the last writable mapping taken
    while (getline(&line, &cap, f) > 0 && m.n < kMaxVmas) {
        unsigned long lo, hi;
        char perm[5];
        int at = 0;
        if (sscanf(line, "%lx-%lx %4s %*s %*s %*s %n", &lo, &hi, perm, &at) != 3 || !at) continue;
        if (perm[0] != 'r' || perm[3] != 'p' || lo >> 47) continue;
        const char *name = line + at;
        const bool w = perm[1] == 'w', x = perm[2] == 'x', file = *name == '/';
        if (consts) {
            if (w || !file || !(strstr(name, "/dyld_sim_shared_cache") || (lo >= kInsertedLo && hi <= kInsertedHi))) continue;
        } else {
            auto ends = [name](const char *s) { const size_t n = strcspn(name, "\n"), k = strlen(s); return n >= k && !memcmp(name + n - k, s, k); };
            const bool zero_fill = w && (!*name || *name == '\n') && lo == file_end;
            if (x || (lo < kNativeLo && !ends("/arm64host") && !ends("/dyld_sim")) || !(file || zero_fill)) continue;
            if (file && (strstr(name, ".aot") || !strncmp(name, "/dev/", 5) || !strncmp(name, "/memfd:", 7))) continue;
            if (w) file_end = hi;
        }
        m.v[m.n++] = {lo, hi, PROT_READ | (w ? PROT_WRITE : 0) | (x ? PROT_EXEC : 0), file};
    }
    free(line);
    fclose(f);
}

// flags[i]: page i of [lo, lo + n pages) is this process's own memory, not a file's page or none
bool own_pages(int pm, u64 lo, u64 n, uint8_t *flags) {
    u64 e[512];
    for (u64 i = 0; i < n;) {
        const u64 k = std::min<u64>(512, n - i);
        if (sys(SYS_pread64, pm, (long)e, k * 8, (lo / kPage + i) * 8) != (long)(k * 8)) return false;
        for (u64 j = 0; j < k; j++) flags[i + j] = (e[j] >> 62 & 1) || ((e[j] >> 63) && !(e[j] >> 61 & 1));  // swapped, or present and anonymous
        i += k;
    }
    return true;
}

// Writes the file from this process's segments.
bool write_file(const std::string &path, int pm, bool consts) {
    static_assert(sizeof(Head) <= 2 * kPage);
    auto m = std::make_unique<Maps>();
    auto h = std::make_unique<Head>();
    std::vector<uint8_t> flags, f;
    std::vector<bool> filled;  // per page of flags: a file's page, or touched
    read_maps(*m, consts);
    h->magic = kMagic;
    auto joins = [&](u64 lo, int prot) {
        const Seg *p = h->segs ? &h->seg[h->segs - 1] : nullptr;
        return p && p->prot == prot && p->lo + p->pages * kPage == lo;
    };
    for (int i = 0; i < m->n; i++) {
        const Vma &v = m->v[i];
        const u64 n = (v.hi - v.lo) / kPage;
        if (n > kMaxPages && !consts) continue;
        f.assign(n, 0);
        if (!own_pages(pm, v.lo, n, f.data())) return false;
        for (u64 a = 0; a < n;) {  // stretches of touched pages
            if (!f[a]) { a++; continue; }
            u64 e = a + 1, c = 1;
            for (u64 j = e; j < n && j < e + kGap; j++) if (f[j]) { e = j + 1; c++; }
            // to the mapping's ends where they are near (the fewer cuts, the fewer mappings), and on from the file's data to
            // its zero-filled data
            if (a < kGap && (v.file || joins(v.lo, v.prot))) a = 0;
            if (v.file && n - e < kGap) e = n;
            const u64 lo = v.lo + a * kPage;
            if ((v.file || c >= 4 || joins(lo, v.prot)) && flags.size() + (e - a) <= kMaxPages) {
                if (joins(lo, v.prot)) h->seg[h->segs - 1].pages += e - a;
                else if (h->segs < kMaxSegs) h->seg[h->segs++] = {lo, e - a, 0, v.prot, (u32)flags.size()};
                else break;
                for (u64 j = a; j < e; j++) { flags.push_back(f[j]); filled.push_back(v.file || f[j]); }
            }
            a = e;
        }
    }
    auto up = [](u64 x) { return (x + kPage - 1) & ~(kPage - 1); };
    h->flags_off = up(sizeof(Head));
    u64 off = up(h->flags_off + flags.size());
    for (u64 i = 0; i < h->segs; i++) { h->seg[i].off = off; off += h->seg[i].pages * kPage; }
    h->size = off;
    const std::string tmp = unique_tmp_path(path);
    const int fd = open(tmp.c_str(), O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0400);
    if (fd < 0) return false;
    bool ok = h->segs && ftruncate(fd, off) == 0 && pwrite(fd, h.get(), sizeof(Head), 0) == (ssize_t)sizeof(Head) &&
              pwrite(fd, flags.data(), flags.size(), h->flags_off) == (ssize_t)flags.size();
    for (u64 i = 0; ok && i < h->segs; i++) {
        const Seg &s = h->seg[i];
        for (u64 p = 0; ok && p < s.pages; p++)
            if (filled[s.first + p]) ok = pwrite(fd, (const void *)(s.lo + p * kPage), kPage, s.off + p * kPage) == (ssize_t)kPage;
    }
    close(fd);
    ok = ok && link(tmp.c_str(), path.c_str()) == 0;
    unlink(tmp.c_str());
    return ok;
}

// The mapping at a, if it is private and readable.
bool mapping(int maps, const Maps *m, u64 a, Vma &v) {
    if (m) {
        for (int i = 0; i < m->n; i++) if (m->v[i].lo <= a && a < m->v[i].hi) { v = m->v[i]; return true; }
        return false;
    }
    ProcmapQuery q{};
    q.size = sizeof q;
    q.query_addr = a;
    if (sys(SYS_ioctl, maps, kProcmapQuery, (long)&q) != 0) return false;
    v = {q.vma_start, q.vma_end, PROT_READ | (q.vma_flags & kProcmapVmaWritable ? PROT_WRITE : 0) | (q.vma_flags & 0x04 /* executable */ ? PROT_EXEC : 0), q.inode != 0};
    return (q.vma_flags & (kProcmapVmaReadable | 0x08 /* shared */)) == kProcmapVmaReadable;
}

struct Counts { u64 segs, shared, differ; };
// Puts the file's segments in the place of this process's. maps: /proc/self/maps for PROCMAP_QUERY, or m where the kernel
// has none.
void take_file(int fd, const Head *h, int maps, const Maps *m, int pm, Counts &c) {
    static const uint8_t zero[kPage] = {};
    const uint8_t *flags = (const uint8_t *)h + h->flags_off;
    uint8_t mine[kMaxPages];
    // memcmp and memcpy are called once before: a first call may write the function's address to a data page
    uint8_t *volatile first = mine;
    __builtin_memcpy(first, zero, kPage);
    if (__builtin_memcmp(first, zero, kPage) != 0) return;
    for (u64 i = 0; i < h->segs; i++) {
        const Seg &s = h->seg[i];
        const u64 len = s.pages * kPage;
        if (s.pages > kMaxPages || !own_pages(pm, s.lo, s.pages, mine) || !memchr(mine, 1, s.pages)) continue;
        const long at = sys(SYS_mmap, 0, len, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, s.off);
        if (failed(at)) continue;
        u64 had = 0, own = 0;
        Vma v{};
        bool fits = true;
        for (u64 p = 0; fits && p < s.pages; p++) {
            const u64 a = s.lo + p * kPage;
            if (a >= v.hi && !(fits = mapping(maps, m, a, v) && v.prot == s.prot)) break;
            uint8_t *to = (uint8_t *)at + p * kPage;
            const uint8_t *from = v.file || mine[p] ? (const uint8_t *)a : zero;  // untouched zero-filled data stays untouched
            had += mine[p];
            if (from == zero && !flags[s.first + p]) continue;  // zero in both
            if (__builtin_memcmp(from, to, kPage) == 0) continue;
            __builtin_memcpy(to, from, kPage);
            own++;
        }
        // (a run directory may be mounted noexec; arm64 code is only read)
        if (!fits || own >= had ||
            (!(s.prot & PROT_WRITE) && failed(sys(SYS_mprotect, at, len, s.prot)) && failed(sys(SYS_mprotect, at, len, PROT_READ))) ||
            failed(sys(SYS_mremap, at, len, len, MREMAP_MAYMOVE | MREMAP_FIXED, s.lo))) {
            sys(SYS_munmap, at, len);
            continue;
        }
        c.segs++;
        c.shared += had - own;
        c.differ += own;
    }
}

extern "C" const char __ehdr_start[] __attribute__((visibility("hidden")));

// The phone's files: <run dir>/x86sim-start-<udid>-<which>.pages
std::string file_name(const char *which) {
    const char *dir = getenv("X86SIM_A64_DEBUG_DIR"), *udid = getenv("SIMULATOR_UDID"), *on = getenv("X86SIM_A64_SHARE_START");
    if (!dir || !*dir || !udid || !*udid || (on && atoi(on) == 0) || !(personality(0xffffffff) & ADDR_NO_RANDOMIZE)) return "";
    return std::string(dir) + "/x86sim-start-" + udid + "-" + which + ".pages";
}

// Makes the file if there is none, and takes it.
void share(const std::string &path, const char *what, bool consts) {
    timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    const int pm = open("/proc/self/pagemap", O_RDONLY | O_CLOEXEC), maps = open("/proc/self/maps", O_RDONLY | O_CLOEXEC);
    int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);
    bool made = false;
    if (fd < 0 && errno == ENOENT && pm >= 0) {
        made = write_file(path, pm, consts);
        fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);  // this process's or the one another linked first
    }
    Counts c{};
    struct stat st;
    if (fd >= 0 && pm >= 0 && maps >= 0 && fstat(fd, &st) == 0 && st.st_size >= (off_t)sizeof(Head)) {
        const Head *h = (const Head *)mmap(nullptr, st.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
        if (h != MAP_FAILED) {
            if (h->magic == kMagic && h->size == (u64)st.st_size && h->segs <= kMaxSegs) {
                std::unique_ptr<Maps> m;
                ProcmapQuery q{};
                q.query_addr = (u64)__ehdr_start;
                if (procmap_query(maps, q) != 0) read_maps(*(m = std::make_unique<Maps>()), consts);
                const u64 all = ~0ull;
                u64 old = 0;
                sys(SYS_rt_sigprocmask, SIG_SETMASK, (long)&all, (long)&old, 8);
                take_file(fd, h, maps, m.get(), pm, c);
                sys(SYS_rt_sigprocmask, SIG_SETMASK, (long)&old, 0, 8);
            }
            munmap((void *)h, st.st_size);
        }
    }
    for (int f : {fd, pm, maps}) if (f >= 0) close(f);
    clock_gettime(CLOCK_MONOTONIC, &t1);
    static const bool stats = getenv("X86SIM_A64_STATS") != nullptr;
    if (stats && (c.segs || made))
        logf("%s pages: %lu KB shared in %lu segments, %lu KB differ, %.2f ms%s", what, c.shared * 4, c.segs, c.differ * 4,
             (t1.tv_sec - t0.tv_sec) * 1e3 + (t1.tv_nsec - t0.tv_nsec) / 1e6, made ? " (made the file)" : "");
}
}  // namespace

// exe: the guest program. Called before the library's own thread starts (helper_go).
void share_start_pages(const std::string &exe) {
    const char *dir = getenv("X86SIM_A64_DEBUG_DIR"), *udid = getenv("SIMULATOR_UDID"), *base = strrchr(exe.c_str(), '/');
    if (!base) return;
    if (!strcmp(base, "/launchd_sim")) {  // a boot starts without the files
        const std::string name = std::string("x86sim-start-") + (udid ? udid : "") + "-";
        if (DIR *d = dir && udid ? opendir(dir) : nullptr) {
            while (dirent *e = readdir(d)) if (!strncmp(e->d_name, name.c_str(), name.size())) unlink((std::string(dir) + "/" + e->d_name).c_str());
            closedir(d);
        }
        return;
    }
    if (!strcmp(base, "/xpcproxy_sim")) return;  // becomes another program within ~50 ms
    struct stat st;
    if (stat("/proc/self/task", &st) != 0 || st.st_nlink != 3) return;  // ".", ".." and one thread
    // ld.so finds this library one of a few places, and its data and what lies below it differ with that
    char at[32];
    snprintf(at, sizeof at, "%lx", (unsigned long)__ehdr_start);
    if (const std::string f = file_name(at); !f.empty()) share(f, "start", false);
}

// Where the i-th of the libraries that DYLD_INSERT_LIBRARIES names goes, 0: anywhere. The cache's __DATA_CONST holds
// their addresses, so they have to be the same in every process. Just above where Linux places mappings by itself.
u64 inserted_library_address(const char *path) {
    static const std::string list = [] { const char *e = getenv("X86SIM_A64_DYLD_INSERT_LIBRARIES"); return e ? ":" + std::string(e) + ":" : std::string(); }();
    const size_t at = list.find(std::string(":") + path + ":");
    if (at == std::string::npos) return 0;
    const u64 a = kInsertedLo + std::count(list.begin(), list.begin() + at, ':') * kInsertedSlot;
    return a + kInsertedSlot <= kInsertedHi ? a : 0;
}

// On the helper thread, when the process went quiet (host.cpp, file_trim_once).
void share_const_pages() {
    static const std::string f = file_name("const");
    if (f.empty()) return;
    std::unique_lock prot(g_cache_prot_mu);
    std::lock_guard text(g_text_patch_mu);
    share(f, "const", true);
}
}  // namespace a64
