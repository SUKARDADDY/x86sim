// libarm64jit: a feature flag file is loaded once per process.
//
// libsystem_featureflags reads the flags of a domain from property lists. It keeps each flag it has worked out, but for each
// new one it opens and parses the same files again: Global.plist, GlobalDisclosures.plist and the like and the
// domain's own, ~24 paths a flag, most of them missing. ~140 flags in a cold Settings launch: 80 ms of its main thread's
// 2.5 s, half of it in system calls.
//
// _os_feature_enabled_load(directory, name) returns the parsed file (an xpc dictionary that its callers only read) or NULL
// with errno. Its first instruction is read by the JIT as "svc #kFeatureFileSvc" (MemoryReadCode, as in swiftconf.cpp; guest
// memory is not written, and the block, a host call, is not in the AOT image): the first call for a file runs the
// function, its answer serves the later ones. So a process sees one version of each file, as it does of each flag.
// X86SIM_A64_FEATURE_FILES_ONCE=0 turns it off.
#include "a64.h"
#include <atomic>
#include <cstdlib>
#include <cstring>
#include <iterator>
#include <mutex>
#include <unordered_map>
#include <utility>

namespace a64 {
namespace {
constexpr u32 kEntry[] = {0xa9bc5ff8 /* stp x24, x23, [sp, #-64]! */, 0xa90157f6, 0xa9024ff4, 0xa9037bfd, 0x9100c3fd, 0xd11043ff, 0xaa0103f3, 0xaa0003e1};
constexpr u64 kOpen = 0xa0;  // open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
constexpr u32 kOpenFlags[] = {0x52802081, 0x72a02001};
std::atomic<u64> g_site{0};
struct File { u64 plist; int err; };
std::mutex g_mu;
std::unordered_map<std::string, File> g_files;
thread_local bool t_run = false;  // the next call is ours: the function itself

bool is_site(u64 a) {
    return !(a & 3) && in_cache_text(a, kOpen + sizeof kOpenFlags) && *(const u32 *)a == kEntry[0] && !memcmp((const void *)a, kEntry, sizeof kEntry) &&
           !memcmp((const void *)(a + kOpen), kOpenFlags, sizeof kOpenFlags);
}
}  // namespace

std::optional<u32> feature_file_read_code(u64 a) {
    static const bool on = !(getenv("X86SIM_A64_FEATURE_FILES_ONCE") && atoi(getenv("X86SIM_A64_FEATURE_FILES_ONCE")) == 0);
    const u64 known = g_site.load(std::memory_order_relaxed);
    if (!on || (known ? a != known : !is_site(a))) return std::nullopt;
    g_site.store(a, std::memory_order_relaxed);
    return 0xd4000001u | (kFeatureFileSvc << 5);
}

void feature_file_step(GuestThread &t, u64 site) {
    const char *dir = (const char *)t.x(0), *name = (const char *)t.x(1);
    if (std::exchange(t_run, false) || !dir || !name) {  // the replaced instruction, and on
        const u64 sp = t.sp() - 64;
        *(u64 *)sp = t.x(24), *(u64 *)(sp + 8) = t.x(23);
        t.set_x(31, sp);
        return;
    }
    const std::string key = std::string(dir) + name;
    File f{};
    bool known;
    {
        std::lock_guard<std::mutex> l(g_mu);
        const auto it = g_files.find(key);
        if ((known = it != g_files.end())) f = it->second;
    }
    if (!known) {
        t_run = true;
        f.plist = t.call(site, {t.x(0), t.x(1)});
        f.err = *g_darwin->error();
        static const u64 retain = cache_export_address("/usr/lib/system/libxpc.dylib", "_xpc_retain");
        if (!f.plist || retain) {
            if (f.plist) t.call(retain, {f.plist});
            std::lock_guard<std::mutex> l(g_mu);
            g_files.emplace(key, f);  // (if another thread was first, this one just stays allocated)
        }
    }
    if (!f.plist) *g_darwin->error() = f.err;
    t.set_x(0, f.plist);
    t.jit->SetPC(t.x(30));
}

}  // namespace a64
