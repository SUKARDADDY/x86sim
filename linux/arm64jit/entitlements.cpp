// libarm64jit: a process's own entitlements, parsed once.
//
// libxpc's xpc_copy_entitlement_for_self(name) asks csops for the process's entitlements, parses the property list
// (XML in a simulator) into a dictionary, takes one value and drops the rest, each time. CFPreferences asks it for every
// search list it makes (hasSharedPreferenceEntitlementForDomain, only in the simulator): 340 times in a cold Settings
// launch, 240 ms of its main thread's 2.7 s. The entitlements cannot change while the process runs (libxpc keeps them
// itself elsewhere: _xpc_runtime_get_self_entitlements), so the dictionary is made once and handed out again.
//
// The function's call of _xpc_copy_entitlements is read by the JIT as "svc #kEntitlementsSvc" (MemoryReadCode, as in
// swiftconf.cpp; guest memory is not written, and the block, a host call, is not in the AOT image). The site is known by
// the code around it, which nothing else in the cache has. X86SIM_A64_ENTITLEMENTS_ONCE=0 turns it off.
#include "a64.h"
#include <atomic>
#include <cstdlib>
#include <iterator>

namespace a64 {
namespace {
// the function up to its xpc_retain of the value; 0: a bl
constexpr u32 kFn[] = {
    0xa9be4ff4, 0xa9017bfd, 0x910043fd, 0xaa0003f4, 0 /* _xpc_get_self_audit_token */, 0xaa0003f3, 0 /* getpid */, 0xaa1303e1,
    0 /* _xpc_copy_entitlements(pid, token) */, 0xb4000140, 0xaa0003f3, 0xb4000154, 0xaa1403e1, 0 /* xpc_dictionary_get_value */,
    0xaa0003f4, 0xb4000100, 0xaa1403e0, 0 /* xpc_retain */,
};
constexpr u64 kSite = 4 * 8, kRetain = 4 * 17;
std::atomic<u64> g_site{0}, g_dict{0};

bool is_site(u64 a) {
    if ((a & 3) || !in_cache_text(a - kSite, sizeof kFn)) return false;
    const u32 *w = (const u32 *)(a - kSite);
    if (w[7] != kFn[7]) return false;
    for (size_t i = 0; i < std::size(kFn); i++)
        if (kFn[i] ? w[i] != kFn[i] : w[i] >> 26 != 0x25) return false;
    return true;
}
u64 call_target(u64 bl) { return bl + (u64)((int64_t)((int32_t)(*(const u32 *)bl << 6) >> 6) * 4); }
}  // namespace

std::optional<u32> entitlements_read_code(u64 a) {
    static const bool on = !(getenv("X86SIM_A64_ENTITLEMENTS_ONCE") && atoi(getenv("X86SIM_A64_ENTITLEMENTS_ONCE")) == 0);
    const u64 known = g_site.load(std::memory_order_relaxed);
    if (!on || (known ? a != known : !is_site(a))) return std::nullopt;
    g_site.store(a, std::memory_order_relaxed);
    return 0xd4000001u | (kEntitlementsSvc << 5);
}

// At the call: x0 = the process's pid, x1 = its audit token. Returns the dictionary, retained, in x0.
void entitlements_step(GuestThread &t, u64 site) {
    const u64 retain = call_target(site - kSite + kRetain);
    u64 dict = g_dict.load(std::memory_order_acquire);
    if (dict) {
        t.call(retain, {dict});
    } else if ((dict = t.call(call_target(site), {t.x(0), t.x(1)}))) {
        t.call(retain, {dict});  // g_dict's (if another thread was first, this one just stays allocated)
        u64 none = 0;
        g_dict.compare_exchange_strong(none, dict);
    }
    t.set_x(0, dict);
    t.set_x(30, site + 4);
}

}  // namespace a64
