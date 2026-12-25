// The phone's clock at another speed (device feature "clock", `x86sim clock`; core clock.rs writes the file).
//
// An app whose main thread, as translated code, needs longer than a frame shows its animations with frames missing, on a
// fast host too: it is one thread. With every clock and timer of the phone at, say, half speed, the phone has twice as
// long for each frame and shows more of them; the app's own stutters stay. Everything in the phone (apps, SpringBoard,
// backboardd, x86Sim's own services) is arm64 code, and that reaches a clock or a timed wait in two ways only: the
// counter register (GuestThread::GetCNTPCT) and the exports of the host libraries, this library's thunks. So the speed
// is applied here, at that edge, and nowhere else. Darling, the Metal host, the GPU and the network stay on real time.
//
// One idea keeps the clocks consistent: the phone's clock is the real one minus a lag, the same lag for mach time and for
// the date. In a stretch of constant speed, from r0 (ns, CLOCK_MONOTONIC):  lag(n) = lag0 + (n - r0) * (1 - speed).
// Reads subtract the lag; a deadline goes to the real moment at which the phone's clock reaches it, a timeout to the time
// from now to that moment. The clocks never step, and boot time + uptime is the date as before.
//
// The file has two copies of a pair of stretches; `cur` names the good one, so a writer that dies half way leaves the old
// one. A pair is the stretch until r0 of its second and that second one: a writer sets r0 a few ms ahead, and all
// processes change speed at the same moment. Without the feature X86SIM_A64_CLOCK is unset and every thunk keeps its own
// handler.
//
// A wait is right for the speed at its start. If the phone is sped up during one, it ends late; if it is slowed, the waits
// that can be asked for again are, and the others end early (a comment says which).
#include "a64.h"

#include <algorithm>
#include <atomic>
#include <climits>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <map>
#include <string>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include <vector>

namespace a64 {
namespace {
struct Stretch { u64 r0; int64_t lag0; u64 q; };  // q: speed * 2^20
struct Pair { Stretch before, now; };
struct File { u64 magic; std::atomic<u64> cur; Pair p[2]; };  // core clock.rs writes this layout
constexpr u64 kMagic = 0x314b434f4c433436ull;                 // "64CLOCK1"
constexpr u64 kOne = 1u << 20;
constexpr u64 kFar = 1ull << 60;  // 36 years: "never", left as it is
using i128 = __int128;
const File *g_clock;

u64 now_of(clockid_t c) { timespec t; clock_gettime(c, &t); return (u64)t.tv_sec * 1000000000ull + (u64)t.tv_nsec; }
u64 mono() { return now_of(CLOCK_MONOTONIC); }

// What the date is ahead of CLOCK_MONOTONIC (NTP changes it). The two clocks cannot be read at once: a reading says
// between which bounds the difference is, and the known one stays while it is inside them. So it is the same from read to
// read, and a thread that is preempted between the two moves nothing.
u64 date_ahead() {
    static std::atomic<int64_t> known{INT64_MIN};
    int64_t lo, hi, k = known.load(std::memory_order_relaxed);
    for (int n = 0;; n++) {
        const u64 a = mono(), c = now_of(CLOCK_REALTIME), b = mono();
        lo = (int64_t)(c - b); hi = (int64_t)(c - a);
        if (k != INT64_MIN || hi - lo < 1000 || n == 20) break;
    }
    if (k >= lo && k <= hi) return (u64)k;
    k = k == INT64_MIN ? lo + (hi - lo) / 2 : std::clamp(k, lo, hi);
    known.store(k, std::memory_order_relaxed);
    return (u64)k;
}

Pair pair() {
    for (;;) {
        const u64 c = g_clock->cur.load(std::memory_order_acquire);
        Pair p;
        memcpy(&p, (const void *)&g_clock->p[c & 1], sizeof p);
        std::atomic_thread_fence(std::memory_order_acquire);
        if (g_clock->cur.load(std::memory_order_relaxed) == c) return p;
    }
}
// (a reading from before s: its thread was held up while the speed changed; it gets the first moment of s, a later one than
// any that was read)
u64 shown(const Stretch &s, u64 n) { n = std::max(n, s.r0); return n - (u64)(s.lag0 + (int64_t)((i128)(int64_t)(n - s.r0) * (int64_t)(kOne - s.q) >> 20)); }
// CLOCK_MONOTONIC -> the phone's mach clock (ns)
u64 phone(u64 n) { const Pair p = pair(); return shown(n >= p.now.r0 ? p.now : p.before, n); }
// a moment that is past, as the phone's clock showed it; one older than the two stretches gets the lag they began with, so
// it is never ahead of the phone's now
u64 past(u64 n) { const Stretch s = pair().before; return n < s.r0 ? n - (u64)s.lag0 : phone(n); }
// the first moment at which the phone's mach clock shows d: now if it has
u64 real(u64 d) {
    const u64 n = mono();
    const Pair p = pair();
    const u64 at = shown(n >= p.now.r0 ? p.now : p.before, n);
    if (d <= at) return n;
    const Stretch &s = n >= p.now.r0 || d > shown(p.now, p.now.r0) ? p.now : p.before;
    const u64 base = shown(s, s.r0);  // what it shows at r0
    return s.r0 + (u64)(int64_t)(((i128)(int64_t)(d - base) * kOne + (int64_t)s.q - 1) / (int64_t)s.q);
}
// how long a phone duration that starts now is really
u64 span(u64 d) {
    if (d == 0 || d >= kFar) return d;
    const u64 n = mono();
    return real(phone(n) + d) - n;
}
u64 date() { return phone(mono()) + date_ahead(); }
u64 uptime_of(u64 date) { const u64 a = date_ahead(); return date > a ? date - a : 1; }  // (one from before the boot is past)
u64 date_deadline(u64 d) { return d == 0 || d >= 3 * kFar ? d : real(uptime_of(d)) + date_ahead(); }
// the guest's 24 MHz ticks, rounded so that nothing comes early
u64 ns_up(u64 ticks) { return (u64)(((unsigned __int128)ticks * 125 + 2) / 3); }
u64 ticks_up(u64 ns) { return (u64)(((unsigned __int128)ns * 3 + 124) / 125); }
u64 deadline_ticks(u64 t) { return t == 0 || t >= kFar / 42 ? t : ticks_up(real(ns_up(t))); }
u64 span_ticks(u64 t) { return t == 0 || t >= kFar / 42 ? t : ticks_up(span(ns_up(t))); }

std::vector<Handler> g_base;  // by thunk: the handler it has without the clock (all wrapped before guest code runs)
void base(GuestThread &t, u32 i) { g_base[i](t, i); }
template <int Arg> void c_deadline(GuestThread &t, u32 i) { t.set_x(Arg, deadline_ticks(t.x(Arg))); base(t, i); }

u64 up(u64 n, u64 unit) { return (n + unit - 1) / unit; }
u64 ns_of(const timespec &t) { return (u64)t.tv_sec * 1000000000ull + (u64)t.tv_nsec; }
bool sane(const timespec &t) { return t.tv_sec >= 0 && (u64)t.tv_sec < 3 * (kFar / 1000000000ull) && t.tv_nsec >= 0 && t.tv_nsec < 1000000000; }
timespec ts_of(u64 n) { return {(time_t)(n / 1000000000ull), (long)(n % 1000000000ull)}; }
struct GuestTimeval {  // struct timeval: 64-bit seconds, 32-bit microseconds
    int64_t sec; int32_t usec, pad;
    bool sane() const { return sec >= 0 && sec < 1000000000 && usec >= 0 && usec < 1000000; }
    u64 ns() const { return (u64)sec * 1000000000ull + (u64)usec * 1000ull; }
    void set_us(u64 us) { sec = (int64_t)(us / 1000000ull); usec = (int32_t)(us % 1000000ull); }
};
// a 32-bit timeout in `unit` ns: 0 (do not wait, or for ever) and ~0 stay
u32 span32(u32 v, u64 unit) { return v == 0 || v == ~0u ? v : (u32)std::min<u64>(up(span(v * unit), unit), 0xfffffffeu); }

// ---- reads
void c_mach_time(GuestThread &t, u32) { t.set_x(0, tb_ns_to_ticks(phone(mono()))); }
void c_gettimeofday(GuestThread &t, u32 i) {
    auto *tv = (GuestTimeval *)t.x(0);
    base(t, i);
    if (tv && (u32)t.x(0) == 0) tv->set_us(date() / 1000);
}
void c_mach_get_times(GuestThread &t, u32 i) {  // (u64 *absolute, u64 *continuous, struct timespec *date)
    u64 *a = (u64 *)t.x(0), *c = (u64 *)t.x(1);
    auto *ts = (timespec *)t.x(2);
    base(t, i);
    if ((u32)t.x(0) != 0) return;
    const u64 p = phone(mono());
    if (a) *a = tb_ns_to_ticks(p);
    if (c) *c = tb_ns_to_ticks(p);
    if (ts) *ts = ts_of(p + date_ahead());
}
void c_clock_get_time(GuestThread &t, u32 i) {  // (clock_serv, mach_timespec_t *): the date (CALENDAR_CLOCK) or the uptime
    u32 *ts = (u32 *)t.x(1);
    base(t, i);
    if (!ts || (u32)t.x(0) != 0) return;
    const u64 d = date(), p = phone(mono()), n = (u64)ts[0] > d / 2000000000ull ? d : p;
    ts[0] = (u32)(n / 1000000000ull); ts[1] = (u32)(n % 1000000000ull);
}
// when a process started and ended: Darling has it from the real clock, and an app takes its age from it
void started(GuestTimeval *v) { if (v->sec > 0) { const u64 a = date_ahead(); v->set_us((past(v->ns() - a) + a) / 1000); } }
void c_rusage(GuestThread &t, u32 i) {  // proc_pid_rusage(pid, flavor, buffer): ri_proc_start_abstime, ri_proc_exit_abstime
    u64 *ri = (u64 *)t.x(2);
    base(t, i);
    if (ri && (u32)t.x(0) == 0) for (int k : {10, 11}) if (ri[k]) ri[k] = tb_ns_to_ticks(past(ns_up(ri[k])));
}
void c_sysctl(GuestThread &t, u32 i) {  // (mib, n, old, size_t *length, ...): KERN_PROC's kinfo_proc (648 bytes) begins with p_starttime
    const int *mib = (const int *)t.x(0);
    const bool procs = mib && (u32)t.x(1) >= 3 && mib[0] == 1 /* CTL_KERN */ && mib[1] == 14 /* KERN_PROC */;
    auto *old = (uint8_t *)t.x(2);
    const u64 *len = (const u64 *)t.x(3);
    base(t, i);
    if (procs && old && len && (u32)t.x(0) == 0) for (u64 at = 0; at + 648 <= *len; at += 648) started((GuestTimeval *)(old + at));
}
void c_pidinfo(GuestThread &t, u32 i) {  // (pid, flavor, arg, buffer, size): proc_bsdinfo's pbi_start_tvsec
    const bool bsd = (u32)t.x(1) == 2 /* PROC_PIDTASKALLINFO */ || (u32)t.x(1) == 3 /* PROC_PIDTBSDINFO */;
    auto *buf = (uint8_t *)t.x(3);
    base(t, i);
    if (bsd && buf && (int)t.x(0) >= 136) started((GuestTimeval *)(buf + 120));
}
void c_timer_cancel(GuestThread &t, u32 i) {  // (timer, u64 *deadline)
    u64 *p = (u64 *)t.x(1);
    base(t, i);
    if (p && t.x(0) == 0 && *p) *p = tb_ns_to_ticks(phone(ns_up(*p)));
}

// ---- sleeps and waits. They ask again when they time out while the phone's clock is short of the end, as it is when it
// was slowed during the wait: a sleep is never shorter than asked. `set` puts the real end (CLOCK_MONOTONIC) in place;
// `late`: the answer that means "timed out", besides ETIMEDOUT as an error (other answers >= 0 can be a count).
constexpr int kTimedOut = 60 /* ETIMEDOUT */, kMachTimedOut = 49 /* KERN_OPERATION_TIMED_OUT */, kNone = INT_MIN;
template <class Set> void wait(GuestThread &t, u32 i, u64 end, int late, Set set) {
    u64 x[8];
    for (int k = 0; k < 8; k++) x[k] = t.x(k);
    for (;;) {
        set(real(end));
        base(t, i);
        const int r = (int)t.x(0);
        for (int k = 1; k < 8; k++) t.set_x(k, x[k]);  // (a call that a signal ended is made again: restart_kicked_call)
        const bool timed_out = r == late || r == -kTimedOut || (r == -1 && *g_darwin->error() == kTimedOut);
        if (!timed_out || phone(mono()) >= end) return;
        t.set_x(0, x[0]);
    }
}
u64 left(u64 end, u64 unit = 1) { const u64 n = mono(); return end > n ? up(end - n, unit) : 1; }  // 0 is "for ever" to some
u64 in(u64 ns) { return phone(mono()) + ns; }

void c_wait_until(GuestThread &t, u32 i) {  // mach_wait_until(ticks)
    if (t.x(0) == 0 || t.x(0) >= kFar / 42) return base(t, i);
    wait(t, i, ns_up(t.x(0)), 0, [&](u64 e) { t.set_x(0, ticks_up(e)); });
}
void c_semwait_signal(GuestThread &t, u32 i) {  // (cond_sem, mutex_sem, timeout, relative, i64 sec, i32 nsec): nanosleep
    const timespec ts{(time_t)t.x(4), (long)(int32_t)t.x(5)};
    if (!(u32)t.x(2) || !sane(ts) || ns_of(ts) == 0) return base(t, i);
    const bool rel = (u32)t.x(3);
    bool again = false;
    wait(t, i, rel ? in(ns_of(ts)) : uptime_of(ns_of(ts)), kNone, [&](u64 e) {
        if (again) t.set_x(1, 0);  // it signals mutex_sem first: once
        again = true;
        const timespec r = ts_of(rel ? left(e) : e + date_ahead());
        t.set_x(4, (u64)r.tv_sec); t.set_x(5, (u64)r.tv_nsec);
    });
}
// (cond, mutex, const struct timespec *). Not asked again: between two waits it would miss a signal. One that times out too
// early returns as if it was signalled, which any caller has to expect of a condition.
template <bool Relative> void c_cond_timedwait(GuestThread &t, u32 i) {
    auto *p = (const timespec *)t.x(2);
    if (!p || !sane(*p) || ns_of(*p) == 0) return base(t, i);
    const u64 end = Relative ? in(ns_of(*p)) : uptime_of(ns_of(*p));
    // Darling's libpthread takes microseconds, rounded down
    const timespec r = ts_of(up(Relative ? left(real(end)) : real(end) + date_ahead(), 1000) * 1000);
    t.set_x(2, (u64)&r);
    base(t, i);
    if ((int)t.x(0) == kTimedOut && phone(mono()) < end) t.set_x(0, 0);
}
void c_sem_timedwait(GuestThread &t, u32 i) {  // semaphore_timedwait(sem, mach_timespec_t in one register)
    const u64 s = (u32)t.x(1), n = t.x(1) >> 32;
    if (n >= 1000000000u || s + n == 0) return base(t, i);
    wait(t, i, in(s * 1000000000ull + n), kMachTimedOut, [&](u64 e) { const timespec r = ts_of(left(e)); t.set_x(1, std::min<u64>(r.tv_sec, ~0u) | (u64)r.tv_nsec << 32); });
}
void c_sem_timedwait_trap(GuestThread &t, u32 i) {  // (sem, sec, nsec)
    const u64 s = (u32)t.x(1), n = (u32)t.x(2);
    if (n >= 1000000000u || s + n == 0) return base(t, i);
    wait(t, i, in(s * 1000000000ull + n), kMachTimedOut, [&](u64 e) { const timespec r = ts_of(left(e)); t.set_x(1, std::min<u64>(r.tv_sec, ~0u)); t.set_x(2, (u64)r.tv_nsec); });
}
void c_ulock_wait(GuestThread &t, u32 i) {  // (op, addr, value, u32 us)
    if (!(u32)t.x(3)) return base(t, i);
    wait(t, i, in((u32)t.x(3) * 1000ull), kNone, [&](u64 e) { t.set_x(3, std::min<u64>(left(e, 1000), ~0u)); });
}
void c_ulock_wait2(GuestThread &t, u32 i) {  // (op, addr, value, u64 ns, value2); ULF_DEADLINE: a mach time
    if ((u32)t.x(0) & 0x02000000) return c_deadline<3>(t, i);
    if (t.x(3) == 0 || t.x(3) >= kFar) return base(t, i);
    wait(t, i, in(t.x(3)), kNone, [&](u64 e) { t.set_x(3, left(e)); });
}
void c_poll(GuestThread &t, u32 i) {  // (fds, n, int ms)
    const int ms = (int)t.x(2);
    if (ms <= 0) return base(t, i);
    wait(t, i, in((u64)ms * 1000000ull), 0, [&](u64 e) { t.set_x(2, std::min<u64>(left(e, 1000000), INT_MAX)); });
}

// ---- timeouts of calls that must not be made twice (a message sent, a semaphore signalled, a changelist taken), and
// timers: right for the speed at the call, so early if the phone is slowed before they end. libdispatch and CFRunLoop look at the clock again before they fire anything.
template <int Arg, u64 Unit> void c_span32(GuestThread &t, u32 i) { t.set_x(Arg, span32((u32)t.x(Arg), Unit)); base(t, i); }
void c_msg2(GuestThread &t, u32 i) {  // mach_msg2_internal(data, options, ...): the timeout only with MACH_SEND/RCV_TIMEOUT
    if (t.x(1) & 0x110) t.set_x(7, span32((u32)t.x(7), 1000000));
    base(t, i);
}
void c_msg_overwrite(GuestThread &t, u32 i) {  // options in x1, the timeout in x5
    if (t.x(1) & 0x110) t.set_x(5, span32((u32)t.x(5), 1000000));
    base(t, i);
}
void c_thread_switch(GuestThread &t, u32 i) {  // (thread, option, ms): SWITCH_OPTION_NONE has no time
    if ((u32)t.x(1)) t.set_x(2, span32((u32)t.x(2), 1000000));
    base(t, i);
}
void c_sem_timedwait_signal(GuestThread &t, u32 i) {  // (wait, signal, mach_timespec_t in one register)
    const u64 s = (u32)t.x(2), n = t.x(2) >> 32;
    if (n < 1000000000u) { const timespec r = ts_of(span(s * 1000000000ull + n)); t.set_x(2, std::min<u64>(r.tv_sec, ~0u) | (u64)r.tv_nsec << 32); }
    base(t, i);
}
void c_sem_timedwait_signal_trap(GuestThread &t, u32 i) {  // (wait, signal, sec, nsec)
    const u64 s = (u32)t.x(2), n = (u32)t.x(3);
    if (n < 1000000000u) { const timespec r = ts_of(span(s * 1000000000ull + n)); t.set_x(2, std::min<u64>(r.tv_sec, ~0u)); t.set_x(3, (u64)r.tv_nsec); }
    base(t, i);
}
void c_select(GuestThread &t, u32 i) {
    GuestTimeval c;
    if (auto *p = (const GuestTimeval *)t.x(4); p && p->sane()) { c.set_us(up(span(p->ns()), 1000)); t.set_x(4, (u64)&c); }
    base(t, i);
}
template <int Arg> void c_timespec(GuestThread &t, u32 i) {  // a const struct timespec *: from now
    timespec c;
    if (auto *p = (const timespec *)t.x(Arg); p && sane(*p)) { c = ts_of(span(ns_of(*p))); t.set_x(Arg, (u64)&c); }
    base(t, i);
}
void itimer_shown(GuestTimeval *v) {  // {interval, value}: what is left of a real one, on the phone's clock
    const u64 n = mono(), p = phone(n);
    for (int k = 0; k < 2; k++) if (v[k].sane()) v[k].set_us(up(phone(n + v[k].ns()) - p, 1000));
}
void c_setitimer(GuestThread &t, u32 i) {  // (which, const struct itimerval *, old): the others count CPU time
    GuestTimeval c[2], *old = (GuestTimeval *)t.x(2);
    const bool is_real = (u32)t.x(0) == 0 /* ITIMER_REAL */;
    if (auto *p = (const GuestTimeval *)t.x(1); p && is_real && p[0].sane() && p[1].sane()) {
        for (int k = 0; k < 2; k++) c[k].set_us(up(span(p[k].ns()), 1000));
        t.set_x(1, (u64)c);
    }
    base(t, i);
    if (old && is_real && (u32)t.x(0) == 0) itimer_shown(old);
}
void c_getitimer(GuestThread &t, u32 i) {  // (which, struct itimerval *)
    auto *v = (GuestTimeval *)t.x(1);
    const bool is_real = (u32)t.x(0) == 0;
    base(t, i);
    if (v && is_real && (u32)t.x(0) == 0) itimer_shown(v);
}
void c_timer_arm_leeway(GuestThread &t, u32 i) { t.set_x(3, span_ticks(t.x(3))); c_deadline<2>(t, i); }  // (timer, flags, deadline, leeway)

// EVFILT_TIMER changes, in place (layouts: timebase_handler, handlers.cpp). Mach times stay ticks for the handler behind
// us; seconds, ms, us and dates become ns.
template <size_t Size, size_t FflagsOff, size_t DataOff, int LeewayOff> void timers(uint8_t *list, int n) {
    constexpr u32 kSeconds = 1, kUs = 2, kNs = 4, kAbsolute = 8, kLeeway = 0x10, kMachTime = 0x100;
    for (int k = 0; k < n; k++) {
        uint8_t *e = list + k * Size;
        int16_t filter; u32 ff; int64_t d; u64 lee = 0;
        memcpy(&filter, e + 8, 2); memcpy(&ff, e + FflagsOff, 4); memcpy(&d, e + DataOff, 8);
        if (filter != -7 || d <= 0) continue;
        const bool has_leeway = LeewayOff >= 0 && (ff & kLeeway);
        if (has_leeway) memcpy(&lee, e + LeewayOff, 8);
        if (ff & kMachTime) {
            d = (int64_t)(ff & kAbsolute ? deadline_ticks((u64)d) : span_ticks((u64)d));
            lee = span_ticks(lee);
        } else {
            const u64 unit = ff & kSeconds ? 1000000000ull : ff & kUs ? 1000ull : ff & kNs ? 1ull : 1000000ull;
            if ((u64)d >= 3 * kFar / unit) continue;
            d = (int64_t)(ff & kAbsolute ? date_deadline((u64)d * unit) : span((u64)d * unit));
            lee = lee < kFar / unit ? span(lee * unit) : kFar;
            ff = (ff & ~(kSeconds | kUs)) | kNs;
        }
        memcpy(e + FflagsOff, &ff, 4); memcpy(e + DataOff, &d, 8);
        if (has_leeway) memcpy(e + LeewayOff, &lee, 8);
    }
}
template <size_t Size, size_t FflagsOff, size_t DataOff, int LeewayOff, int TimeoutArg> void c_kevent(GuestThread &t, u32 i) {
    std::vector<uint8_t> copy;  // callers may use theirs again
    if (auto *cl = (const uint8_t *)t.x(1); cl && (int)t.x(2) > 0) {
        copy.assign(cl, cl + (size_t)(int)t.x(2) * Size);
        timers<Size, FflagsOff, DataOff, LeewayOff>(copy.data(), (int)t.x(2));
        t.set_x(1, (u64)copy.data());
    }
    if constexpr (TimeoutArg >= 0) c_timespec<TimeoutArg>(t, i);
    else base(t, i);
}
}  // namespace

__attribute__((constructor(102))) static void clock_open() {  // after a64_penv
    const char *path = getenv("X86SIM_A64_CLOCK");
    if (!path || !timebase_apple()) return;
    const int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return;
    struct stat st;
    if (fstat(fd, &st) == 0 && st.st_size >= (off_t)sizeof(File)) {
        void *m = mmap(nullptr, sizeof(File), PROT_READ, MAP_SHARED, fd, 0);
        if (m != MAP_FAILED && ((const File *)m)->magic == kMagic) g_clock = (const File *)m;
    }
    close(fd);
}
u64 clock_counter(u64 ns) { return g_clock ? phone(ns) : ns; }
void clock_qos_changes(void *list, int n) { if (g_clock && list) timers<72, 24, 32, 48>((uint8_t *)list, n); }

void clock_wrap(u32 i) {
    if (!g_clock) return;
    static const std::map<std::string, Handler> m = {
        // (Darling's continuous time is its absolute time)
        {"_mach_absolute_time", c_mach_time}, {"_mach_approximate_time", c_mach_time}, {"_kdebug_timestamp", c_mach_time},
        {"_mach_continuous_time", c_mach_time}, {"_mach_continuous_approximate_time", c_mach_time},
        {"_mach_absolute_time_kernel", c_mach_time}, {"_mach_continuous_time_kernel", c_mach_time},
        {"___gettimeofday", c_gettimeofday}, {"___commpage_gettimeofday", c_gettimeofday},
        {"_mach_get_times", c_mach_get_times}, {"_clock_get_time", c_clock_get_time}, {"_mk_timer_cancel", c_timer_cancel},
        {"_proc_pid_rusage", c_rusage}, {"_sysctl", c_sysctl}, {"___sysctl", c_sysctl}, {"_proc_pidinfo", c_pidinfo},
        {"_mach_wait_until", c_wait_until}, {"___semwait_signal", c_semwait_signal}, {"___semwait_signal_nocancel", c_semwait_signal},
        {"_pthread_cond_timedwait", c_cond_timedwait<false>}, {"_pthread_cond_timedwait$NOCANCEL", c_cond_timedwait<false>},
        {"_pthread_cond_timedwait_relative_np", c_cond_timedwait<true>},
        {"_semaphore_timedwait", c_sem_timedwait}, {"_semaphore_timedwait_trap", c_sem_timedwait_trap},
        {"_semaphore_timedwait_signal", c_sem_timedwait_signal}, {"_semaphore_timedwait_signal_trap", c_sem_timedwait_signal_trap},
        {"___ulock_wait", c_ulock_wait}, {"___ulock_wait2", c_ulock_wait2},
        {"_poll", c_poll}, {"_poll$NOCANCEL", c_poll}, {"___poll_nocancel", c_poll},
        {"_select", c_select}, {"_select$NOCANCEL", c_select}, {"_select$DARWIN_EXTSN", c_select},
        {"_select$DARWIN_EXTSN$NOCANCEL", c_select}, {"___select", c_select}, {"___select_nocancel", c_select},
        {"_pselect", c_timespec<4>}, {"_pselect$NOCANCEL", c_timespec<4>},
        {"_pselect$DARWIN_EXTSN", c_timespec<4>}, {"_pselect$DARWIN_EXTSN$NOCANCEL", c_timespec<4>},
        {"___pselect", c_timespec<4>}, {"___pselect_nocancel", c_timespec<4>},
        {"_mach_msg", c_msg_overwrite}, {"_mach_msg_trap", c_msg_overwrite}, {"_mach_msg_overwrite", c_msg_overwrite},
        {"_mach_msg_overwrite_trap", c_msg_overwrite}, {"_mach_msg2_internal", c_msg2}, {"_mach_msg2_trap", c_msg2},
        {"_thread_switch", c_thread_switch}, {"_syscall_thread_switch", c_thread_switch},
        {"_setitimer", c_setitimer}, {"_getitimer", c_getitimer},
        {"_mk_timer_arm", c_deadline<1>}, {"_mk_timer_arm_leeway", c_timer_arm_leeway},
        {"_mach_eventlink_wait_until", c_deadline<4>}, {"_mach_eventlink_signal_wait_until", c_deadline<5>},
        {"___mach_eventlink_wait_until", c_deadline<2>}, {"___mach_eventlink_signal_wait_until", c_deadline<3>},
        {"_kevent", c_kevent<32, 12, 16, -1, 5>}, {"_kevent64", c_kevent<48, 12, 16, 40, 6>},
        {"_kevent_qos", c_kevent<72, 24, 32, 48, -1>}, {"_kevent_id", c_kevent<72, 24, 32, 48, -1>},
    };
    const auto it = m.find(g_thunks[i].name);
    if (it == m.end() || g_thunks[i].fn == h_missing) return;
    if (g_base.size() <= i) g_base.resize(i + 1);
    g_base[i] = g_thunks[i].fn;
    g_thunks[i].fn = it->second;
}
}  // namespace a64
