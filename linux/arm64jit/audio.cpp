// libarm64jit: CoreAudio's HAL entries run libsimaudio's replacements (host/simaudio).
//
// libsimaudio is the whole audio HAL of a simulator process (simaudio.c says why). It used to take over CoreAudio's
// public HAL functions with __interpose tuples, and dyld then resolved each one and patched every use of it in the dyld
// cache, in every app whether it ever made a sound or not: ~19 ms of a Settings start (dyld_sim's end 301 -> 282 ms
// without the library). Now the translator does it at the functions themselves: each entry listed in entries.h reads as
// "svc #kAudioEntrySvc" (MemoryReadCode; guest memory is not written), and the handler continues in the replacement
// libsimaudio registered for it, with the caller's registers and return address, so callers inside and outside the
// cache all get it, CoreAudio's own calls of its public functions included. libsimaudio registers its table from its
// constructor (svc #kAudioRegSvc: x0 the table of {name, function}, x1 its length; x0 back: how many it redirects).
// Until then, or in a process without libsimaudio, an entry runs CoreAudio's code: the entry's first instruction,
// "sub sp, sp, #N" in all of them (an entry that starts otherwise is not redirected), is done by the handler.
// The CoreAudio chunk of the AOT image is keyed by x86sim_a64_dyld_patches (dyldsim.cpp), so an image built before
// keeps CoreAudio's entries until it is rebuilt. X86SIM_A64_AUDIO_REDIRECT=0 turns it off (libsimaudio then has no
// effect: CoreAudio's own HAL client answers, without objects).
#include "a64.h"
#include <algorithm>
#include <atomic>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>
#include <vector>

namespace a64 {

namespace {
constexpr const char *kNames[] = {
#define X(orig, rep) #orig,
#include "../../host/simaudio/entries.h"
#undef X
};
constexpr size_t kCount = sizeof kNames / sizeof kNames[0];
struct Entry { u64 addr = 0; u32 word = 0; std::atomic<u64> repl{0}; };
Entry g_entries[kCount];
u64 g_lo = ~0ull, g_hi = 0;  // the entries' span: most code reads are outside it
bool is_sub_sp(u32 w) { return (w & 0xff8003ffu) == 0xd10003ffu; }  // sub sp, sp, #imm{, lsl #12}
}  // namespace

void audio_prepare(const std::string &cache_path) {
    if (const char *e = getenv("X86SIM_A64_AUDIO_REDIRECT"); e && atoi(e) == 0) return;
    std::vector<u64> addrs;
    const auto names = cache_exports(cache_path, "/System/Library/Frameworks/CoreAudio.framework/CoreAudio", &addrs, nullptr,
                                     nullptr, /*optional=*/true);
    for (size_t i = 0; i < names.size(); i++) {
        if (addrs[i] == ~0ull || names[i].size() < 2) continue;
        for (size_t k = 0; k < kCount; k++)
            if (!strcmp(names[i].c_str() + 1, kNames[k])) {
                if (auto w = cache_read_u32(cache_path, addrs[i]); w && is_sub_sp(*w)) {
                    g_entries[k].addr = addrs[i], g_entries[k].word = *w;
                    g_lo = std::min(g_lo, addrs[i]), g_hi = std::max(g_hi, addrs[i]);
                }
                break;
            }
    }
}

bool audio_found() {
    size_t n = 0;
    for (const Entry &e : g_entries) n += e.addr != 0;
    static const bool ok = patch_found("CoreAudio HAL entries for libsimaudio", n == kCount);
    if (n && n != kCount) logf("CoreAudio HAL entries: %zu of %zu found", n, kCount);
    return ok;
}

std::optional<u32> audio_read_code(u64 a) {
    if (a < g_lo || a > g_hi) return std::nullopt;
    for (const Entry &e : g_entries)
        if (e.addr == a) return 0xd4000001u | (kAudioEntrySvc << 5);
    return std::nullopt;
}

void audio_entry_step(GuestThread &t, u64 entry) {
    for (Entry &e : g_entries) {
        if (e.addr != entry) continue;
        if (const u64 r = e.repl.load(std::memory_order_acquire)) {
            t.jit->SetPC(r);
            return;
        }
        const u32 w = e.word;  // CoreAudio's own code: its first instruction here, the rest from entry + 4
        t.jit->SetSP(t.sp() - ((u64)((w >> 10) & 0xfff) << ((w >> 22) & 1 ? 12 : 0)));
        return;
    }
    die("audio: svc at %#llx, which is no CoreAudio entry", (unsigned long long)entry);
}

void audio_register_step(GuestThread &t) {
    const u64 table = t.x(0), n = t.x(1);
    u64 done = 0;
    for (u64 i = 0; i < n && i < 256; i++) {
        const u64 name = GuestThread::rd<u64>(table + 16 * i), fn = GuestThread::rd<u64>(table + 16 * i + 8);
        char s[64] = {};
        for (size_t j = 0; j + 1 < sizeof s && (s[j] = GuestThread::rd<char>(name + j)); j++) {}
        for (size_t k = 0; k < kCount; k++)
            if (g_entries[k].addr && fn && !strcmp(s, kNames[k])) {
                g_entries[k].repl.store(fn, std::memory_order_release);
                done++;
                break;
            }
    }
    t.set_x(0, done);
}

}  // namespace a64
