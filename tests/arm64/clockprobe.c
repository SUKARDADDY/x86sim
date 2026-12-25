// Speed 9: the guest's clocks side by side. Swift Concurrency's deadlines come from clock_gettime(CLOCK_UPTIME_RAW /
// CLOCK_MONOTONIC_RAW) and must be in mach_absolute_time / mach_continuous_time's epoch and units for dispatch.
// Then no clock goes back and no wait ends early: clockprobe [SECONDS] [MS] reads the clocks on two threads and makes
// every kind of timed wait of about MS over and over, each on a thread of its own, for SECONDS. Exit 1: one did. A longer
// run is for `x86sim clock` changing the speed meanwhile (a wait that is slowed while it runs may then be early if the
// call cannot be made again: kevent, select, mach_msg, the deadline waits).
#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <errno.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/event.h>
#include <sys/select.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

static mach_timebase_info_data_t tb;
static uint64_t ticks(uint64_t ns) { return ns * tb.denom / tb.numer; }
static double ms_of(uint64_t t) { return (double)t * tb.numer / tb.denom / 1e6; }
static uint64_t date_ns(void) { struct timeval t; gettimeofday(&t, 0); return t.tv_sec * NSEC_PER_SEC + t.tv_usec * NSEC_PER_USEC; }
static struct timespec ts(uint64_t ns) { return (struct timespec){ ns / NSEC_PER_SEC, ns % NSEC_PER_SEC }; }

// ---- a wait of ns each: 0, or an error to print
static int (*ulock_wait)(uint32_t, void*, uint64_t, uint32_t), (*ulock_wait2)(uint32_t, void*, uint64_t, uint64_t, uint64_t);
static int (*sync_timeout)(void*, uint64_t, size_t, uint32_t, uint32_t, uint64_t), (*sync_deadline)(void*, uint64_t, size_t, uint32_t, uint32_t, uint64_t);
static uint32_t word = 1;
static int timed_out(int r) { return r < 0 && errno == ETIMEDOUT ? 0 : r < 0 ? errno : -1; }
static int w_nanosleep(uint64_t ns) { struct timespec t = ts(ns); return nanosleep(&t, 0); }
static int w_wait_until(uint64_t ns) { return mach_wait_until(mach_absolute_time() + ticks(ns)); }
static int w_select(uint64_t ns) { struct timeval t = { ns / NSEC_PER_SEC, ns % NSEC_PER_SEC / 1000 }; return select(0, 0, 0, 0, &t); }
static int w_poll(uint64_t ns) { return poll(0, 0, (int)(ns / NSEC_PER_MSEC)); }
static int w_cond(uint64_t ns, int relative) {
	pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER; pthread_cond_t c = PTHREAD_COND_INITIALIZER; int r;
	const uint64_t up = mach_absolute_time() + ticks(ns); const struct timespec end = ts(date_ns() + ns);
	pthread_mutex_lock(&m);
	do {  // a condition can wake for nothing
		const uint64_t now = mach_absolute_time(); const struct timespec left = ts(now < up ? (uint64_t)(ms_of(up - now) * 1e6) + 1 : 1);
		r = relative ? pthread_cond_timedwait_relative_np(&c, &m, &left) : pthread_cond_timedwait(&c, &m, &end);
	} while (r == 0);
	pthread_mutex_unlock(&m); return r == ETIMEDOUT ? 0 : r;
}
static int w_cond_date(uint64_t ns) { return w_cond(ns, 0); }
static int w_cond_relative(uint64_t ns) { return w_cond(ns, 1); }
static int w_machsem(uint64_t ns) {
	semaphore_t s; semaphore_create(mach_task_self(), &s, SYNC_POLICY_FIFO, 0);
	const int r = semaphore_timedwait(s, (mach_timespec_t){ (unsigned)(ns / NSEC_PER_SEC), (int)(ns % NSEC_PER_SEC) });
	semaphore_destroy(mach_task_self(), s); return r == KERN_OPERATION_TIMED_OUT ? 0 : r ? r : -1;
}
static int w_machmsg(uint64_t ns) {
	mach_port_t p; struct { mach_msg_header_t h; char b[256]; } m; mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &p);
	const int r = mach_msg(&m.h, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof m, p, (unsigned)(ns / NSEC_PER_MSEC), 0);
	mach_port_mod_refs(mach_task_self(), p, MACH_PORT_RIGHT_RECEIVE, -1); return r == MACH_RCV_TIMED_OUT ? 0 : r ? r : -1;
}
static int w_ulock(uint64_t ns) { return timed_out(ulock_wait(1, &word, 1, (uint32_t)(ns / 1000))); }
static int w_ulock2(uint64_t ns) { return timed_out(ulock_wait2(1, &word, 1, ns, 0)); }
static int w_ulock2_deadline(uint64_t ns) { return timed_out(ulock_wait2(1 | 0x02000000 /* ULF_DEADLINE */, &word, 1, mach_absolute_time() + ticks(ns), 0)); }
static int w_sync(uint64_t ns) { return timed_out(sync_timeout(&word, 1, 4, 0, 32 /* OS_CLOCK_MACH_ABSOLUTE_TIME */, ns)); }
static int w_sync_deadline(uint64_t ns) { return timed_out(sync_deadline(&word, 1, 4, 0, 32, mach_absolute_time() + ticks(ns))); }
static int w_kevent(uint64_t ns) { const int q = kqueue(); struct kevent e; const struct timespec t = ts(ns); const int r = kevent(q, 0, 0, &e, 1, &t); close(q); return r; }
static int ktimer(unsigned flags, int64_t data) {
	const int q = kqueue(); struct kevent e; EV_SET(&e, 1, EVFILT_TIMER, EV_ADD | EV_ONESHOT, flags, data, 0);
	const int r = kevent(q, &e, 1, &e, 1, 0); close(q); return r == 1 ? 0 : -1;
}
static int w_ktimer(uint64_t ns) { return ktimer(NOTE_NSECONDS, ns); }
static int w_ktimer_mach(uint64_t ns) { return ktimer(NOTE_MACHTIME | NOTE_ABSOLUTE, mach_absolute_time() + ticks(ns)); }
static int w_ktimer_date(uint64_t ns) { return ktimer(NOTE_NSECONDS | NOTE_ABSOLUTE, date_ns() + NSEC_PER_USEC + ns); }
static int dsem(dispatch_time_t t) { dispatch_semaphore_t s = dispatch_semaphore_create(0); const long r = dispatch_semaphore_wait(s, t); dispatch_release(s); return r ? 0 : -1; }
static int w_dsem(uint64_t ns) { return dsem(dispatch_time(DISPATCH_TIME_NOW, ns)); }
static int w_dsem_date(uint64_t ns) { return dsem(dispatch_walltime(0, ns)); }
static int w_dgroup(uint64_t ns) {
	dispatch_group_t g = dispatch_group_create(); dispatch_group_enter(g);
	const long r = dispatch_group_wait(g, dispatch_time(DISPATCH_TIME_NOW, ns)); dispatch_group_leave(g); dispatch_release(g); return r ? 0 : -1;
}
static void wake(void* s) { dispatch_semaphore_signal(s); }
static int after(dispatch_time_t t) {
	dispatch_semaphore_t s = dispatch_semaphore_create(0); dispatch_after_f(t, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), s, wake);
	dispatch_semaphore_wait(s, DISPATCH_TIME_FOREVER); dispatch_release(s); return 0;
}
static int w_after(uint64_t ns) { return after(dispatch_time(DISPATCH_TIME_NOW, ns)); }
static int w_after_date(uint64_t ns) { return after(dispatch_walltime(0, ns)); }

static struct probe { const char* name; int (*f)(uint64_t); int n, err; double early, late; } waits[] = {
	{"nanosleep", w_nanosleep}, {"mach_wait_until", w_wait_until}, {"select", w_select}, {"poll", w_poll}, {"condition, date", w_cond_date},
	{"condition, relative", w_cond_relative}, {"semaphore_timedwait", w_machsem}, {"mach_msg", w_machmsg}, {"__ulock_wait", w_ulock},
	{"__ulock_wait2", w_ulock2}, {"__ulock_wait2, deadline", w_ulock2_deadline}, {"os_sync_wait, timeout", w_sync}, {"os_sync_wait, deadline", w_sync_deadline},
	{"kevent timeout", w_kevent}, {"kevent timer", w_ktimer}, {"kevent timer, mach deadline", w_ktimer_mach}, {"kevent timer, date", w_ktimer_date},
	{"dispatch_semaphore", w_dsem}, {"dispatch_semaphore, date", w_dsem_date}, {"dispatch_group_wait", w_dgroup}, {"dispatch_after", w_after}, {"dispatch_after, date", w_after_date} };
enum { kWaits = sizeof waits / sizeof *waits };
static volatile int over; static uint64_t len;
static void* waiter(void* p) {
	struct probe* w = p;
	for (uint64_t ns = len; !over; ns = len + (ns * 7 + 1234567) % len) {  // len to 2 * len: not all at once
		ns -= ns % NSEC_PER_MSEC;
		const uint64_t a = mach_absolute_time(); const int r = w->f(ns); const double d = ms_of(mach_absolute_time() - a) - ns / 1e6;
		if (r) w->err = r;
		if (-d > w->early) w->early = -d;
		if (d > w->late) w->late = d;
		w->n++;
	}
	return 0;
}

static double back[4]; static const char* const clocks[4] = { "mach_absolute_time", "counter register", "gettimeofday", "CLOCK_REALTIME" };
static _Atomic uint64_t last[4];  // the newest reading of any thread
static uint64_t clock_now(int i) {
	uint64_t v;
	if (i == 0) return mach_absolute_time();
	if (i == 2) return date_ns();
	if (i == 3) return clock_gettime_nsec_np(CLOCK_REALTIME);
	__asm__ volatile("isb\n mrs %0, cntvct_el0" : "=r"(v));
	return v;
}
static void* reader(void* p) {
	while (!over) for (int i = 0; i < 4; i++) {
		uint64_t was = last[i]; const uint64_t v = clock_now(i);
		const double b = v >= was ? 0 : i < 2 ? ms_of(was - v) : (was - v) / 1e6;
		if (b > back[i]) back[i] = b;
		while (v > was && !__c11_atomic_compare_exchange_weak(&last[i], &was, v, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST)) {}
	}
	return 0;
}

int main(int argc, char** argv) {
	mach_timebase_info(&tb);
	printf("timebase %u/%u\n", tb.numer, tb.denom);
	printf("mach_absolute_time    %llu\n", (unsigned long long)mach_absolute_time());
	printf("mach_continuous_time  %llu\n", (unsigned long long)mach_continuous_time());
	printf("mach_approximate_time %llu\n", (unsigned long long)mach_approximate_time());
	const struct { const char* n; clockid_t c; } cs[] = { {"CLOCK_REALTIME", CLOCK_REALTIME}, {"CLOCK_MONOTONIC", CLOCK_MONOTONIC},
		{"CLOCK_MONOTONIC_RAW", CLOCK_MONOTONIC_RAW}, {"CLOCK_MONOTONIC_RAW_APPROX", CLOCK_MONOTONIC_RAW_APPROX},
		{"CLOCK_UPTIME_RAW", CLOCK_UPTIME_RAW}, {"CLOCK_UPTIME_RAW_APPROX", CLOCK_UPTIME_RAW_APPROX} };
	for (int i = 0; i < 6; i++) {
		struct timespec t = {0}; int r = clock_gettime(cs[i].c, &t);
		printf("%-26s r=%d %lld.%09ld  nsec_np %llu\n", cs[i].n, r, (long long)t.tv_sec, t.tv_nsec, (unsigned long long)clock_gettime_nsec_np(cs[i].c));
	}
	printf("mach_absolute_time    %llu\n", (unsigned long long)mach_absolute_time());

	const double secs = argc > 1 ? atof(argv[1]) : 1;
	len = (argc > 2 ? atoi(argv[2]) : 50) * NSEC_PER_MSEC;
	*(void**)&ulock_wait = dlsym(RTLD_DEFAULT, "__ulock_wait"); *(void**)&ulock_wait2 = dlsym(RTLD_DEFAULT, "__ulock_wait2");
	*(void**)&sync_timeout = dlsym(RTLD_DEFAULT, "os_sync_wait_on_address_with_timeout"); *(void**)&sync_deadline = dlsym(RTLD_DEFAULT, "os_sync_wait_on_address_with_deadline");
	if (!ulock_wait || !ulock_wait2 || !sync_timeout || !sync_deadline) return puts("a wait is missing"), 2;
	pthread_t th[kWaits + 2];
	for (int i = 0; i < kWaits; i++) pthread_create(&th[i], 0, waiter, &waits[i]);
	for (int i = kWaits; i < kWaits + 2; i++) pthread_create(&th[i], 0, reader, 0);
	w_nanosleep((uint64_t)(secs * 1e9)); over = 1;
	for (int i = 0; i < kWaits + 2; i++) pthread_join(th[i], 0);
	int bad = 0;
	for (int i = 0; i < 4; i++) { bad += back[i] > 0; printf("%-28s went back by at most %.6f ms%s\n", clocks[i], back[i], back[i] > 0 ? "  BACK" : ""); }
	for (struct probe* w = waits; w < waits + kWaits; w++) {
		const int e = w->early > 0 || w->err; bad += e;
		printf("%-28s %4d waits, early by at most %.3f ms, late by at most %.3f ms%s", w->name, w->n, w->early, w->late, e ? "  EARLY" : "");
		if (w->err) printf(" (answer %d)", w->err);
		printf("\n");
	}
	return bad != 0;
}
