// libarm64jit: the svc boundary between guest arm64 code and native x86 Darwin code.
//
// Guest -> native: thunk i is reached by "svc #i" (the runtime itself never executes svc; number 0x80 is never a thunk
// of ours: "svc #0x80" is a guest's own XNU syscall, h_xnu_syscall). dynarmic's CallSVC runs the
// handler with the guest state flushed; the handler reads x0-x7/d0-d7 and the guest stack, calls the native function
// (System V: x0-x5 -> rdi..r9, x6/x7 and further stack slots -> the native stack, d0-d7 -> xmm0-7), and writes
// x0/x1/d0/d1. The guest continues at the "ret" after the svc.
// Native -> guest: guest_callable(pc) returns a native trampoline that enters the guest function on the calling thread.
#include "a64.h"
#include <atomic>
#include <cerrno>
#include <cstdio>
#include <mutex>
#include <set>
#include <unordered_set>
#include <map>
#include <tuple>
#include <algorithm>
#include <ctime>
#include <sys/stat.h>
#include <unordered_map>
#include <sys/mman.h>
#include <unistd.h>

namespace a64 {

Thunk *g_thunks;
char *g_names;
static constexpr u32 kNameBytes = 4u << 20;
u64 g_exit_stub;
static uint32_t *g_stub_page;  // svc #i; ret for every thunk i (helpers that are not dylib exports use these)
static constexpr size_t kMaxThunks = 0xff00;
// Published length of g_thunks. add_thunk appends under g_thunks_mu then release-stores this; CallSVC
// acquire-loads before indexing. Reserved address space for kMaxThunks, so it never moves — without that,
// a concurrent push_back reallocate raced CallSVC's `call *fn` (SIGSEGV at GuestThread::CallSVC+0x7ae,
// same rip offset in every PosterBoard/SpringBoard/WidgetRenderer crash under the shared cache).
static std::mutex g_thunks_mu;
static std::atomic<uint32_t> g_n_thunks{0};

void emit_stub(uint32_t *at, u32 index) {
    at[0] = 0xD4000001u | (index << 5);  // svc #index
    at[1] = 0xD65F03C0u;                 // ret
}

void boundary_init() {
    g_thunks = (Thunk *)mmap(nullptr, kMaxThunks * sizeof(Thunk), PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (g_thunks == MAP_FAILED) die("cannot map the thunk table");
    g_names = (char *)mmap(nullptr, kNameBytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (g_names == MAP_FAILED) die("cannot map the thunk names");
    g_stub_page = (uint32_t *)mmap(nullptr, (kMaxThunks + 1) * 8, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (g_stub_page == MAP_FAILED) die("cannot map the stub page");
    g_exit_stub = (u64)&g_stub_page[kMaxThunks * 2];
    emit_stub(&g_stub_page[kMaxThunks * 2], kExitSvc);
}

// The names of thunks and stubs (~2,300 in every process, 35 KB) lie behind each other and are never freed. The first is "".
static std::mutex g_names_mu;
static u32 g_names_used = 1;
Name keep_name(std::string_view n) {
    std::lock_guard<std::mutex> lock(g_names_mu);
    if (n.size() >= kNameBytes - g_names_used) die("too many thunk names");
    const Name name{g_names_used};
    memcpy(g_names + g_names_used, n.data(), n.size());
    g_names_used += (u32)n.size() + 1;
    return name;
}

// Where threads wait: run loops, workers and timers (Thunk::waits)
static bool waits_in(std::string_view name) {
    static constexpr std::string_view w[] = {
        "_mach_msg", "_mach_msg_overwrite", "_mach_msg_trap", "_mach_msg_overwrite_trap", "_mach_msg2_trap", "_mach_msg2_internal",
        "_mach_msg_server", "_kevent", "_kevent64", "_kevent_qos", "_kevent_id", "_semaphore_wait", "_semaphore_wait_trap",
        "_semaphore_timedwait", "_semaphore_timedwait_trap", "___psynch_cvwait", "___ulock_wait", "___ulock_wait2", "___semwait_signal",
        "___semwait_signal_nocancel", "___workq_kernreturn", "_pthread_cond_wait", "_pthread_cond_timedwait",
        "_pthread_cond_timedwait_relative_np", "_select", "_select$DARWIN_EXTSN", "___select", "_poll", "___poll_nocancel", "_read",
        "___read_nocancel", "_recvmsg", "_recvfrom", "_accept", "_sigwait", "___sigwait", "_sigsuspend", "___sigsuspend"};
    return std::find(std::begin(w), std::end(w), name) != std::end(w);
}
u32 add_thunk(Name name, Handler fn, const void *native, int nfixed) {
    std::lock_guard<std::mutex> lock(g_thunks_mu);
    u32 i = g_n_thunks.load(std::memory_order_relaxed);
    if (i == kXnuSvc) {  // svc #0x80 is the guest's own XNU syscall (a64.h kXnuSvc), not a thunk of ours
        g_thunks[i] = {h_xnu_syscall, nullptr, keep_name("<xnu syscall>"), 0};
        emit_stub(&g_stub_page[2 * i], i);
        i++;
    }
    if (i >= kMaxThunks) die("too many thunks");
    g_thunks[i] = {fn, native, name, nfixed, waits_in(name.c_str())};
    emit_stub(&g_stub_page[2 * i], i);
    g_n_thunks.store(i + 1, std::memory_order_release);
    return i;
}
// The thunks of the libsystem stubs and of libarm64jit itself, their names and their code (~110 KB) are the same in every
// process without address space randomization, and never change: the pages that are full now come from a file that the
// processes share. Nobody writes them meanwhile (both locks) or later; a thread that reads one while its mapping is replaced
// finds the same bytes in the new one.
void share_thunk_tables() {
    std::lock_guard<std::mutex> thunks(g_thunks_mu), names(g_names_mu);
    const size_t n = g_n_thunks.load(std::memory_order_relaxed);
    const std::pair<void *, size_t> parts[] = {
        {g_thunks, n * sizeof(Thunk) & ~4095ull}, {g_names, g_names_used & ~4095ull}, {g_stub_page, n * 8 & ~4095ull}};
    std::vector<std::span<const uint8_t>> bytes;
    for (const auto &[p, size] : parts) bytes.push_back({(const uint8_t *)p, size});
    const int fd = content_file("thunks", bytes);
    if (fd < 0) return;
    off_t off = 0;
    for (const auto &[p, size] : parts) {
        if (size && mmap(p, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, fd, off) == MAP_FAILED) die("cannot map the shared thunk tables");
        off += (off_t)size;
    }
    close(fd);
}
u64 stub_code(u32 index) { return (u64)&g_stub_page[2 * index]; }
uint32_t thunk_count() { return g_n_thunks.load(std::memory_order_acquire); }

// ---- generic handlers ---------------------------------------------------------------------------------------------
static void ncall(GuestThread &t, const void *fn, u64 *ints, NRet &r) {
    u64 fps[8];
    for (int i = 0; i < 8; i++) fps[i] = t.d(i);
    a64_ncall(fn, ints, fps, &r);
}
static void set_result(GuestThread &t, const NRet &r) {
    t.set_x(0, r.rax); t.set_x(1, r.rdx); t.set_d(0, r.xmm0); t.set_d(1, r.xmm1);
}

// X86SIM_A64_BIGCOPY=<bytes> (debug): memmove/memcpy/memset/bzero/memset_pattern calls of at least that size are
// summed per (function, guest return address, caller one frame up); touching $X86SIM_SCRATCH-style path
// X86SIM_A64_BIGCOPY_DUMP (a Linux path) makes the process log its top 20 by bytes and reset (who fills/copies bitmaps)
static const u64 g_bigcopy = getenv("X86SIM_A64_BIGCOPY") ? strtoull(getenv("X86SIM_A64_BIGCOPY"), nullptr, 0) : 0;
static void bigcopy(GuestThread &t, u32 i, const u64 *ints) {
    const std::string &n = g_thunks[i].name;
    const bool bz = n.find("bzero") != std::string::npos;
    if (!bz && n.find("memmove") == std::string::npos && n.find("memcpy") == std::string::npos && n.find("memset") == std::string::npos) return;
    const u64 len = bz ? ints[1] : ints[2];
    if (len < g_bigcopy) return;
    const u64 fp = t.x(29);
    struct Agg { u64 calls, bytes; };
    static std::mutex mu; static std::map<std::tuple<u32, u64, u64>, Agg> agg; static time_t last;
    std::lock_guard l(mu);
    auto &e = agg[{i, t.x(30), fp > 0x10000 && !(fp & 7) ? *(u64 *)(fp + 8) : 0}];
    e.calls++; e.bytes += len;
    const time_t now = time(nullptr);
    if (now == last) return;
    last = now;
    const char *dp = getenv("X86SIM_A64_BIGCOPY_DUMP");
    struct stat st;
    if (!dp || stat(dp, &st) != 0 || now - st.st_mtime > 2) return;
    std::vector<std::pair<u64, decltype(agg)::const_iterator>> v;
    for (auto it = agg.begin(); it != agg.end(); ++it) v.push_back({it->second.bytes, it});
    std::sort(v.begin(), v.end(), [](auto &x, auto &y) { return x.first > y.first; });
    for (size_t k = 0; k < v.size() && k < 20; k++)
        logf("bigcopy %s calls=%lu bytes=%lu lr=%#lx up=%#lx", g_thunks[std::get<0>(v[k].second->first)].name.c_str(),
             (unsigned long)v[k].second->second.calls, (unsigned long)v[k].first, (unsigned long)std::get<1>(v[k].second->first),
             (unsigned long)std::get<2>(v[k].second->first));
    logf("bigcopy end");
    agg.clear();
}

void h_generic(GuestThread &t, u32 i) {
    u64 ints[16];
    for (int k = 0; k < 8; k++) ints[k] = t.x(k);
    for (int k = 8; k < 16; k++) ints[k] = t.stack_slot(k - 8);
    if (g_bigcopy) [[unlikely]] bigcopy(t, i, ints);
    NRet r; ncall(t, g_thunks[i].native, ints, r); set_result(t, r);
}
void h_generic_bool(GuestThread &t, u32 i) {
    h_generic(t, i);
    t.set_x(0, t.x(0) & 0xff);
}
// Apple arm64 passes variadic arguments on the stack in 8-byte slots; System V takes them in the next registers.
void h_variadic(GuestThread &t, u32 i) {
    int nf = g_thunks[i].nfixed;
    u64 ints[16];
    for (int k = 0; k < 16; k++) ints[k] = k < nf ? t.x(k) : t.stack_slot(k - nf);
    NRet r; ncall(t, g_thunks[i].native, ints, r); set_result(t, r);
}
void h_noop(GuestThread &, u32) {}
void h_zero(GuestThread &t, u32) { t.set_x(0, 0); }
void h_missing(GuestThread &t, u32 i) {
    static std::mutex mu; static std::set<u32> seen;
    { std::lock_guard l(mu); if (seen.insert(i).second) logf("unimplemented: %s (returns -1/ENOSYS)", g_thunks[i].name.c_str()); }
    *g_darwin->error() = ENOSYS;
    t.set_x(0, ~0ull);
}

// ---- native -> guest trampolines ----------------------------------------------------------------------------------
// 23 bytes each: mov r10, imm64; mov r11, imm64; jmp r11. One per guest function, cached, never freed.
static std::mutex g_tramp_mu;
static std::unordered_map<u64, const void *> g_tramp_of;
static std::unordered_map<const void *, u64> g_guest_of;
static uint8_t *g_tramp_cur, *g_tramp_end;

const void *guest_callable(u64 pc) {
    if (!pc) return nullptr;
    std::lock_guard l(g_tramp_mu);
    if (auto it = g_tramp_of.find(pc); it != g_tramp_of.end()) return it->second;
    if (g_tramp_cur + 32 > g_tramp_end) {
        size_t sz = 1 << 20;
        g_tramp_cur = (uint8_t *)mmap(nullptr, sz, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (g_tramp_cur == MAP_FAILED) die("cannot map trampolines");
        g_tramp_end = g_tramp_cur + sz;
    }
    uint8_t *p = g_tramp_cur;
    g_tramp_cur += 32;
    p[0] = 0x49; p[1] = 0xBA; memcpy(p + 2, &pc, 8);                     // mov r10, pc
    u64 e = (u64)&a64_tramp_entry;
    p[10] = 0x49; p[11] = 0xBB; memcpy(p + 12, &e, 8);                   // mov r11, a64_tramp_entry
    p[20] = 0x41; p[21] = 0xFF; p[22] = 0xE3;                            // jmp r11
    g_tramp_of[pc] = p;
    g_guest_of[p] = pc;
    return p;
}
u64 guest_of_callable(const void *native) {
    std::lock_guard l(g_tramp_mu);
    auto it = g_guest_of.find(native);
    return it == g_guest_of.end() ? 0 : it->second;
}

// ---- printf with guest varargs ------------------------------------------------------------------------------------
// Apple arm64 passes variadic arguments on the stack in 8-byte slots (doubles too) and va_list is a plain pointer to
// those slots, so one formatter serves the ...printf and v...printf forms.
std::string guest_format(const char *f, const u64 *slot) {
    std::string out; char spec[64], buf[512];
    while (*f) {
        if (*f != '%') { out += *f++; continue; }
        if (f[1] == '%') { out += '%'; f += 2; continue; }
        size_t n = 0; spec[n++] = *f++;
        int star_w = -1, star_p = -1;
        while (*f && strchr("-+ #0'", *f) && n < 40) spec[n++] = *f++;
        if (*f == '*') { star_w = (int)*slot++; spec[n++] = *f++; }
        while (*f >= '0' && *f <= '9' && n < 40) spec[n++] = *f++;
        if (*f == '.') {
            spec[n++] = *f++;
            if (*f == '*') { star_p = (int)*slot++; spec[n++] = *f++; }
            while (*f >= '0' && *f <= '9' && n < 40) spec[n++] = *f++;
        }
        bool wide = false;
        while (*f && strchr("hlqjztL", *f) && n < 50) { if (*f != 'h') wide = true; spec[n++] = *f++; }
        char c = *f ? *f++ : 0; spec[n++] = c; spec[n] = 0;
        u64 v = *slot++;
        auto emit = [&](auto arg) {
            if (star_w >= 0 && star_p >= 0) snprintf(buf, sizeof buf, spec, star_w, star_p, arg);
            else if (star_w >= 0) snprintf(buf, sizeof buf, spec, star_w, arg);
            else if (star_p >= 0) snprintf(buf, sizeof buf, spec, star_p, arg);
            else snprintf(buf, sizeof buf, spec, arg);
            out += buf;
        };
        switch (c) {
        case 'f': case 'F': case 'e': case 'E': case 'g': case 'G': case 'a': case 'A': {
            double d; memcpy(&d, &v, 8);
            for (size_t k = 0; k < n; k++) if (spec[k] == 'L') spec[k] = 'l';
            emit(d); break;
        }
        case 's': emit(v ? (const char *)v : "(null)"); break;
        case 'p': emit((void *)v); break;
        case 'c': emit((int)v); break;
        case 'n': break;
        default: if (wide) emit((long long)v); else emit((int)v); break;
        }
    }
    return out;
}

}  // namespace a64
