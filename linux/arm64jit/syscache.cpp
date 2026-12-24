// libarm64jit: answers to system calls that an app repeats. A native call into Darling's libsystem_kernel costs far more
// than on a Mac: a path is resolved component by component (30-110 us when it does not exist: every directory on the way
// is looked at, and listed for a name in another case). A cold Settings launch made 3,700 failing opens
// (libsystem_featureflags asks for ~24 files per flag, 156 times): ~230 ms of its main thread's ~3.6 s.
//
// Missing paths. A path that Darling did not find twice is remembered with the deepest directory of it that exists
// (looked up on Linux; /Volumes/SystemRoot is the host's root) and that directory's names. It stays missing as long as
// that directory is the same one and does not get the next name, in any case. One statx (inode, mtime, ctime) tells
// whether the names still hold; a directory that changed is listed again. Not remembered: a directory reached through a
// symlink (Darling resolves an absolute one in its own root), names that are not plain ASCII.
// The runtime's own files do not change while a phone runs (on a Mac they are on a read-only volume): there a statx
// holds for a second (a system call costs 1-6 us in a container).
// There the first question can be answered too: when the parent or its parent has been listed, and for a bundle's
// Contents/MacOS-style executable (CFBundle looks for X.bundle/MacOS/X in every accessibility bundle at launch; iOS
// bundles are flat).
// X86SIM_A64_PATH_CACHE=0 turns it off, =2 (debug) still asks Darling and logs an answer that differs.
//
// Paths that are there. stat, lstat, getattrlist and statfs of the same path (realpath asks for every directory on the
// way, each time) are answered from the second question's answer while Linux's own metadata of the file is unchanged
// (one statx: everything the answers are made from, ctime included; the access time and the free space are filled in
// anew). Only paths without a symlink in them, so that both worlds mean the same file. X86SIM_A64_STAT_CACHE=0 is off,
// =2 (debug) asks Darling anyway and logs an answer that differs.
//
// csops of the process itself: its entitlements and identity come from the executable it was started from, so they are
// asked once per operation and buffer size (Darling parses the executable for each, ~150 preads; a cold Settings launch
// asks 340 times: 70 ms). X86SIM_A64_CSOPS_CACHE=0 turns it off.
#include "a64.h"
#include <algorithm>
#include <atomic>
#include <cerrno>
#include <cstdlib>
#include <cstring>
#include <dirent.h>
#include <fcntl.h>
#include <memory>
#include <linux/openat2.h>
#include <mutex>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
#include <unordered_map>

namespace a64 {
namespace {

int env_int(const char *n, int def) {
    const char *e = getenv(n);
    return e && *e ? atoi(e) : def;
}
const int g_paths_on = env_int("X86SIM_A64_PATH_CACHE", 1);

struct DirId {
    u64 dev = 0, ino = 0;
    int64_t ms = 0, cs = 0;
    u32 mn = 0, cn = 0;
    bool operator==(const DirId &) const = default;
};
u64 coarse_ns(clockid_t c) {  // the clock of file times (CLOCK_REALTIME_COARSE); no system call
    timespec t;
    clock_gettime(c, &t);
    return (u64)t.tv_sec * 1000000000ull + (u64)t.tv_nsec;
}
// A change within the clock's tick (up to 10 ms) can leave the same time: only an older time identifies the content.
bool settled(int64_t ms, u32 mn, int64_t cs, u32 cn) {
    const u64 old = coarse_ns(CLOCK_REALTIME_COARSE) - 100000000ull;
    return (u64)ms * 1000000000ull + mn < old && (u64)cs * 1000000000ull + cn < old;
}
bool dir_id(const char *path, DirId &d) {
    struct statx s;
    if (statx(AT_FDCWD, path, AT_SYMLINK_NOFOLLOW | AT_STATX_DONT_SYNC, STATX_TYPE | STATX_INO | STATX_MTIME | STATX_CTIME, &s) != 0) return false;
    if (!S_ISDIR(s.stx_mode)) { errno = ENOTDIR; return false; }
    d = {(u64)s.stx_dev_major << 32 | s.stx_dev_minor, s.stx_ino, s.stx_mtime.tv_sec, s.stx_ctime.tv_sec, s.stx_mtime.tv_nsec, s.stx_ctime.tv_nsec};
    return true;
}
constexpr size_t kMaxPaths = 8192;
constexpr size_t kRoot = sizeof "/Volumes/SystemRoot" - 1;
constexpr u64 kSealedFor = 1000000000ull;
bool under_root(const char *p) { return !strncmp(p, "/Volumes/SystemRoot", kRoot) && (p[kRoot] == '/' || !p[kRoot]); }
bool in_runtime(const char *p) {  // p: a Darwin path
    const std::string &r = sim_root();
    return !r.empty() && !strncmp(p, r.c_str(), r.size()) && p[r.size()] == '/';
}
// Names and paths are kept as their hashes only: as strings they were 170 KB in every process, 2 MB in SpringBoard. A name
// takes 64 bits (a collision, one in 10^15, only says that a name may be there), what an answer hangs on 128.
u64 name_hash(std::string_view s) {  // the same in upper and lower case
    u64 h = 0xcbf29ce484222325ull;
    for (char c : s) h = (h ^ (uint8_t)(c >= 'A' && c <= 'Z' ? c + ('a' - 'A') : c)) * 0x100000001b3ull;
    return h ^ h >> 32;
}
struct Key {
    u64 a = 0x243f6a8885a308d3ull, b = 0x13198a2e03707344ull;
    void add(const void *p, size_t n) {
        const auto word = [&](u64 w) {
            a = (a ^ w) * 0x9E3779B97F4A7C15ull, a ^= a >> 32;
            b = (b + w) * 0xD6E8FEB86659FD93ull, b ^= b >> 29;
        };
        word(n);
        for (; n >= 8; n -= 8, p = (const char *)p + 8) { u64 w; memcpy(&w, p, 8); word(w); }
        if (n) { u64 w = 0; memcpy(&w, p, n); word(w); }
    }
    bool operator==(const Key &) const = default;
};
struct KeyHash { size_t operator()(const Key &k) const { return k.a; } };
Key key_of(std::string_view s) { Key k; k.add(s.data(), s.size()); return k; }
// Whether this is (probably) not the first question with this key: most paths are asked for once, and nothing else is
// kept of them. A key pushed out by another one is asked once more.
struct Seen {
    uint16_t at[4096]{};
    bool again(const Key &k) {
        uint16_t &e = at[k.b % 4096];
        const uint16_t v = (uint16_t)(k.b >> 48) | 1;
        if (e == v) return true;
        e = v;
        return false;
    }
};

struct Dir {
    std::string path;  // on Linux
    bool sealed = false;
    std::mutex mu;
    DirId id{};
    u64 checked = 0;  // when id was last right (CLOCK_MONOTONIC_COARSE)
    std::vector<u64> names;  // name_hash, sorted
    bool list() {     // reads the names; false: not to be used (a symlink on the way)
        open_how how{};
        how.flags = O_RDONLY | O_DIRECTORY | O_CLOEXEC;
        how.resolve = RESOLVE_NO_SYMLINKS;
        const int fd = (int)syscall(SYS_openat2, AT_FDCWD, path.c_str(), &how, sizeof how);
        if (fd < 0) return false;
        DIR *d = fdopendir(fd);
        if (!d) { close(fd); return false; }
        names.clear();
        while (const dirent *e = readdir(d)) names.push_back(name_hash(e->d_name));
        closedir(d);
        names.shrink_to_fit();
        std::sort(names.begin(), names.end());
        return true;
    }
    bool has(u64 name) const { return std::binary_search(names.begin(), names.end(), name); }
    // Whether the directory is still there without this name (its hash).
    bool lacks(u64 name) {
        std::lock_guard<std::mutex> l(mu);
        const u64 now = coarse_ns(CLOCK_MONOTONIC_COARSE);
        if (sealed && checked && now - checked < kSealedFor) return !has(name);
        DirId cur;
        if (!dir_id(path.c_str(), cur)) return false;
        if (!checked || !(cur == id)) {
            if (!list()) return false;
            id = settled(cur.ms, cur.mn, cur.cs, cur.cn) ? cur : DirId{};  // else the next question lists it again
        }
        checked = now | 1;
        return !has(name);
    }
};
struct Missing {
    Dir *dir = nullptr;
    u64 next = 0;  // the name it lacks
};
std::mutex g_mu;
std::unordered_map<Key, Missing, KeyHash> g_missing;
Seen g_missed;
std::unordered_map<std::string, Dir> g_dirs;  // never erased: used without the lock

// The deepest existing directory of a missing path and the name missing in it. False: not to be remembered.
bool dir_of_missing(const char *path, Missing &m) {
    std::string p = path + kRoot;
    for (unsigned char c : p) if (c < 0x20 || c >= 0x7f) return false;
    if (p.find("/.") != std::string::npos) return false;  // "..", "." and hidden names: not worth the thought
    std::string next;
    DirId id;
    for (;;) {
        while (p.size() > 1 && p.back() == '/') p.pop_back();
        const size_t s = p.rfind('/');
        if (s == std::string::npos || s == 0) return false;
        next = p.substr(s + 1);
        p.resize(s);
        while (p.size() > 1 && p.back() == '/') p.pop_back();
        if (dir_id(p.c_str(), id)) break;
        if (errno != ENOENT) return false;
    }
    {
        std::lock_guard<std::mutex> l(g_mu);
        m.dir = &g_dirs[p];
        if (m.dir->path.empty()) m.dir->path = p, m.dir->sealed = in_runtime(("/Volumes/SystemRoot" + p + "/").c_str());
    }
    m.next = name_hash(next);
    return m.dir->lacks(m.next);
}
}  // namespace

namespace {
bool runtime_path_missing(const char *path) {
    if (!in_runtime(path) || strstr(path, "/.")) return false;
    std::string p = path + kRoot;
    const bool probe = p.find("/MacOS/") != std::string::npos;
    for (int up = 0; up < 2; up++) {
        while (p.size() > 1 && p.back() == '/') p.pop_back();
        const size_t s = p.rfind('/');
        if (s == std::string::npos || s == 0) break;
        const u64 next = name_hash(std::string_view(p).substr(s + 1));
        p.resize(s);
        while (p.size() > 1 && p.back() == '/') p.pop_back();
        Dir *d = nullptr;
        {
            std::lock_guard<std::mutex> l(g_mu);
            if (const auto it = g_dirs.find(p); it != g_dirs.end()) d = &it->second;
        }
        if (d) return d->sealed && d->checked && d->lacks(next);  // (else it has it: look on)
    }
    Missing m;
    return probe && dir_of_missing(path, m);
}
}  // namespace

// Whether path is known to be missing, still.
bool path_known_missing(const char *path) {
    if (!g_paths_on || !path || !under_root(path)) return false;
    Dir *d;
    u64 next = 0;
    const Key key = key_of(path);
    {
        std::lock_guard<std::mutex> l(g_mu);
        const auto it = g_missing.find(key);
        d = it == g_missing.end() ? nullptr : it->second.dir;
        if (d) next = it->second.next;
    }
    if (!d) return runtime_path_missing(path);
    if (d->lacks(next)) return true;
    std::lock_guard<std::mutex> l(g_mu);
    g_missing.erase(key);
    return false;
}
// Darling answered ENOENT for path.
void path_was_missing(const char *path) {
    if (!g_paths_on || !path || !under_root(path)) return;
    const Key key = key_of(path);
    {
        std::lock_guard<std::mutex> l(g_mu);
        if (g_missing.size() >= kMaxPaths) g_missing.clear();
        if (!g_missed.again(key) || g_missing.count(key)) return;
    }
    Missing m;
    if (!dir_of_missing(path, m)) m.dir = nullptr;  // not to be remembered, but that
    std::lock_guard<std::mutex> l(g_mu);
    g_missing[key] = m;
}
bool path_cache_verify() { return g_paths_on == 2; }

// ---- the runtime's own files -------------------------------------------------------------------------------------
// Darling resolves a path component by component (~20 for a file of the runtime, 40 us an open). When the path is there
// as it is written, with no symlink in it, Linux's open of it is the same file: one openat2 (RESOLVE_NO_SYMLINKS), and
// anything else is Darling's to answer. Only reading, and only the runtime root: what Darling's open does besides (dataless
// files that are fetched when opened, /dev, volfs) is not there. X86SIM_A64_DIRECT_OPEN=0 turns it off.
namespace {
int runtime_fd(const char *path, u64 flags) {
    static const bool on = env_int("X86SIM_A64_DIRECT_OPEN", 1) != 0;
    if (!on || !in_runtime(path) || strstr(path, "/..")) return -1;
    open_how how{};
    how.flags = flags;
    how.resolve = RESOLVE_NO_SYMLINKS;
    const int fd = (int)syscall(SYS_openat2, AT_FDCWD, path + kRoot, &how, sizeof how);
    if (fd < 200) return fd;
    close(fd);  // near a process's limit of descriptors, which Darling checks (iOS: 256)
    return -1;
}
}  // namespace

// open(path, flags) with Darwin's flags: a descriptor, or -1 (ask Darling)
int open_runtime_file(const char *path, u32 flags) {
    // O_NONBLOCK, O_NOFOLLOW, O_NOCTTY, O_DIRECTORY, O_CLOEXEC, all with O_RDONLY
    if (flags & ~(0x4u | 0x100u | 0x20000u | 0x100000u | 0x1000000u)) return -1;
    return runtime_fd(path, O_RDONLY | (flags & 0x4 ? O_NONBLOCK : 0) | (flags & 0x100 ? O_NOFOLLOW : 0) | (flags & 0x20000 ? O_NOCTTY : 0) |
                            (flags & 0x100000 ? O_DIRECTORY : 0) | (flags & 0x1000000 ? O_CLOEXEC : 0));
}
// access(path, F_OK): is it there as written
bool runtime_file_there(const char *path) {
    const int fd = runtime_fd(path, O_PATH | O_CLOEXEC);
    if (fd >= 0) close(fd);
    return fd >= 0;
}

// ---- answers about files -----------------------------------------------------------------------------------------
namespace {
struct FileId {
    u64 dev, ino, mnt, size, blocks;
    u32 mode, nlink, uid, gid;
    int64_t ms, cs;
    u32 mn, cn;
    bool operator==(const FileId &) const = default;
};
bool file_id(const char *path, FileId &f, struct statx &s) {
    if (statx(AT_FDCWD, path, AT_SYMLINK_NOFOLLOW | AT_STATX_DONT_SYNC, STATX_BASIC_STATS | STATX_MNT_ID, &s) != 0) return false;
    if ((s.stx_mask & (STATX_BASIC_STATS | STATX_MNT_ID)) != (STATX_BASIC_STATS | STATX_MNT_ID)) return false;
    f = {(u64)s.stx_dev_major << 32 | s.stx_dev_minor, s.stx_ino, s.stx_mnt_id, s.stx_size, s.stx_blocks, s.stx_mode, s.stx_nlink,
         s.stx_uid, s.stx_gid, s.stx_mtime.tv_sec, s.stx_ctime.tv_sec, s.stx_mtime.tv_nsec, s.stx_ctime.tv_nsec};
    return true;
}
// The answers' layouts (Darwin's 64-bit-inode struct stat and struct statfs)
struct DarwinTime { int64_t sec, nsec; };
struct DarwinStat { u64 a[4]; DarwinTime atime, mtime, ctime, btime; u64 size, blocks, rest[4]; };
static_assert(sizeof(DarwinStat) == 144 && offsetof(DarwinStat, size) == 96);
struct DarwinStatfs { u32 bsize, iosize; u64 blocks, bfree, bavail, files, ffree; char rest[2120]; };
static_assert(sizeof(DarwinStatfs) == 2168);
Key key_of(const FileId &id) {  // (field by field: there is padding between them)
    const u64 v[] = {id.dev, id.ino, id.mnt, id.size, id.blocks, (u64)id.mode << 32 | id.nlink, (u64)id.uid << 32 | id.gid,
                     (u64)id.ms, (u64)id.cs, (u64)id.mn << 32 | id.cn};
    Key k;
    k.add(v, sizeof v);
    return k;
}
struct Known {
    u64 checked = 0;  // as Dir's: a file of the runtime was the same then
    Key id{};         // of its FileId
    u32 size = 0;
    std::unique_ptr<char[]> out;
};
std::mutex g_known_mu;
std::unordered_map<Key, Known, KeyHash> g_known;
Seen g_asked;
const int g_stat_on = env_int("X86SIM_A64_STAT_CACHE", 1);
bool no_symlink(const char *path) {
    open_how how{};
    how.flags = O_PATH | O_CLOEXEC | O_NOFOLLOW;
    how.resolve = RESOLVE_NO_SYMLINKS;
    const int fd = (int)syscall(SYS_openat2, AT_FDCWD, path, &how, sizeof how);
    if (fd >= 0) close(fd);
    return fd >= 0;
}
bool same_space(const DarwinStatfs &d, const struct statfs &l) {
    const auto near = [&](u64 a, u64 b) { return (a > b ? a - b : b - a) < l.f_blocks / 64 + 1; };  // others write meanwhile
    return d.blocks == l.f_blocks && d.files == l.f_files && near(d.bfree, l.f_bfree) && near(d.bavail, l.f_bavail) && near(d.ffree, l.f_ffree);
}
void blank_unset(char *st) {  // what Darling leaves unset in a struct stat: padding, st_gen, the spare words
    memset(&st[28], 0, 4);
    memset(&st[120], 0, 24);
}
}  // namespace

// Answers call `kind` for path (a guest pointer) into buf, or asks `native` and may remember its answer. args: what else
// the answer depends on. Returns the native function's result.
int file_answer(FileAsk kind, const char *path, const std::string &args, void *buf, size_t size, const std::function<int()> &native) {
    if (!g_stat_on || !buf || !under_root(path)) return native();
    const char *linux_path = path[kRoot] ? path + kRoot : "/";
    Key key = key_of(args);
    key.add(path, strlen(path));
    key.a += (u64)kind;
    FileId id;
    struct statx sx;
    bool store = false;
    {
        std::unique_lock<std::mutex> l(g_known_mu);
        if (g_known.size() >= kMaxPaths) g_known.clear();
        const auto it = g_known.find(key);
        if (it == g_known.end()) {
            // worth remembering: the second time, but what costs 100-300 us (Darling reads the mounts) the first time
            store = kind != FileAsk::Stat || g_asked.again(key);
        } else {
            Known &k = it->second;
            const Key want = k.id;
            const u64 now = coarse_ns(CLOCK_MONOTONIC_COARSE);
            if (g_stat_on == 2) {  // debug
                const std::string out(k.out.get(), k.size);
                l.unlock();
                const bool same = file_id(linux_path, id, sx) && key_of(id) == want;
                const int r = native();
                size_t from = kind == FileAsk::Statfs ? 48 : 0, n = r ? 0 : std::min(out.size(), size);
                std::string got((const char *)buf, n);
                if (kind == FileAsk::Stat && n == 144) got.replace(32, 16, out, 32, 16), blank_unset(got.data());
                if (same && (r || got.compare(from, std::string::npos, out, from) != 0)) {
                    size_t at = from;
                    while (at < got.size() && got[at] == out[at]) at++;
                    logf("stat cache: kind %d %s: %d, answers differ at %zu (%02x, was %02x)", (int)kind, path, r, at,
                         at < got.size() ? (uint8_t)got[at] : 0, at < out.size() ? (uint8_t)out[at] : 0);
                }
                return r;
            }
            if (kind != FileAsk::Statfs && now - k.checked < kSealedFor && k.size <= size && in_runtime(path)) {
                memcpy(buf, k.out.get(), k.size);
                return 0;
            }
            k.checked = now;
            const std::string out(k.out.get(), k.size);
            l.unlock();
            struct statfs lf;
            if (file_id(linux_path, id, sx) && key_of(id) == want && out.size() <= size && (kind != FileAsk::Statfs || statfs(linux_path, &lf) == 0)) {
                memcpy(buf, out.data(), out.size());
                if (kind == FileAsk::Stat) {
                    ((DarwinStat *)buf)->atime = {sx.stx_atime.tv_sec, sx.stx_atime.tv_nsec};
                } else if (kind == FileAsk::Statfs) {
                    auto *d = (DarwinStatfs *)buf;
                    d->blocks = lf.f_blocks, d->bfree = lf.f_bfree, d->bavail = lf.f_bavail, d->files = lf.f_files, d->ffree = lf.f_ffree;
                }
                return 0;
            }
            l.lock();
            g_known.erase(key);
        }
    }
    if (!store || !file_id(linux_path, id, sx) || S_ISLNK(id.mode) || !no_symlink(linux_path)) return native();
    if (!settled(id.ms, id.mn, id.cs, id.cn)) return native();
    const int r = native();
    if (r != 0) return r;
    FileId after;
    if (!file_id(linux_path, after, sx) || !(after == id)) return r;
    size_t n = size;
    if (kind == FileAsk::Stat) {
        const auto &d = *(const DarwinStat *)buf;
        const auto same = [](const DarwinTime &a, const statx_timestamp &b) { return a.sec == b.tv_sec && a.nsec == b.tv_nsec; };
        if (!same(d.atime, sx.stx_atime) || !same(d.mtime, sx.stx_mtime) || d.size != sx.stx_size) return r;
    } else if (kind == FileAsk::Attrs) {
        n = *(const u32 *)buf;  // the length of what follows, itself included
        if (n < 4 || n > size) return r;
    } else {
        struct statfs lf;
        if (statfs(linux_path, &lf) != 0 || !same_space(*(const DarwinStatfs *)buf, lf)) return r;
    }
    Known k{coarse_ns(CLOCK_MONOTONIC_COARSE), key_of(id), (u32)n, std::make_unique_for_overwrite<char[]>(n)};
    memcpy(k.out.get(), buf, n);
    if (kind == FileAsk::Stat) blank_unset(k.out.get());
    std::lock_guard<std::mutex> l(g_known_mu);
    g_known[key] = std::move(k);
    return r;
}

// ---- csops --------------------------------------------------------------------------------------------------------
namespace {
struct CsKey {
    u64 fn, op, size;
    bool operator==(const CsKey &) const = default;
};
struct CsAnswer {
    int asked = 0;
    bool known = false;
    NRet r{};
    int err = 0;
    std::string out;  // the bytes it wrote
};
std::mutex g_cs_mu;
pid_t g_cs_pid;  // a fork's child asks again
std::vector<std::pair<CsKey, CsAnswer>> g_cs;
}  // namespace

// ints: the native call's arguments, at: the index of the pid in them (then the operation, buffer and its size). True:
// answered (r, errno and the guest's buffer).
bool csops_cached(const void *fn, const u64 *ints, int at, NRet &r) {
    static const bool on = env_int("X86SIM_A64_CSOPS_CACHE", 1) != 0;
    const u32 op = (u32)ints[at + 1];
    const u64 buf = ints[at + 2], size = ints[at + 3];
    // CS_OPS_CDHASH, _ENTITLEMENTS_BLOB, _IDENTITY, _TEAMID, _DER_ENTITLEMENTS_BLOB; not the status, which can change
    if (!on || (op != 5 && op != 7 && op != 11 && op != 14 && op != 16) || !buf || !size || size > (1u << 20)) return false;
    const pid_t pid = getpid();
    if ((pid_t)ints[at] != pid) return false;
    const CsKey key{(u64)fn, op, size};
    std::lock_guard<std::mutex> l(g_cs_mu);
    if (g_cs_pid != pid) g_cs.clear(), g_cs_pid = pid;
    CsAnswer *a = nullptr;
    for (auto &[k, v] : g_cs) if (k == key) a = &v;
    if (!a) {
        if (g_cs.size() >= 64) return false;
        a = &g_cs.emplace_back(key, CsAnswer{}).second;
    }
    if (++a->asked == 2) {  // twice into buffers of our own: what is the same in both was written
        std::string b[2] = {std::string(size, '\xa5'), std::string(size, '\x5a')};
        NRet rr[2];
        int er[2];
        for (int k = 0; k < 2; k++) {
            u64 args[16];
            memcpy(args, ints, sizeof args);
            args[at + 2] = (u64)b[k].data();
            const u64 fps[8] = {};
            a64_ncall(fn, args, fps, &rr[k]);
            er[k] = (int)rr[k].rax == -1 ? *g_darwin->error() : 0;
        }
        size_t n = 0;
        while (n < size && b[0][n] == b[1][n]) n++;
        bool prefix = true;
        for (size_t k = n; k < size; k++) prefix &= b[0][k] == '\xa5' && b[1][k] == '\x5a';
        if (prefix && rr[0].rax == rr[1].rax && er[0] == er[1]) {
            a->known = true, a->r = rr[0], a->err = er[0];
            a->out.assign(b[0], 0, n);
        }
    }
    if (!a->known) return false;
    memcpy((void *)buf, a->out.data(), a->out.size());
    if (a->err) *g_darwin->error() = a->err;
    r = a->r;
    return true;
}

}  // namespace a64
