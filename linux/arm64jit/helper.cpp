// The library's one thread for what it does now and then: freeing (gheap.cpp, the file pages' trim), saving (jitcache.cpp)
// and serving the debugging tools (host.cpp). Each had a thread of its own that slept nearly all the time, and a sleeping
// thread keeps ~40 KB (its kernel stack and task, the top of its stack, a page table for it), in every process of a phone.
//
// The thread is not one of Darling's: it blocks every signal (a process-directed one, the SIGTERM a WebKit helper gets
// when its host app dies, ran Darling's handler, which needs the thread's darlingserver RPC socket: there is none, so it
// aborted), and logf writes for it by plain Linux calls (g_non_darling_thread). It has the normal priority: gheap's locks
// are taken on it. Work that should give way to everything else goes to a thread that ends with it (helper_low).
#include "a64.h"
#include <climits>
#include <csignal>
#include <ctime>
#include <semaphore.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <thread>
#include <unistd.h>

namespace a64 {
namespace {
struct Job { double due; std::function<double()> run; };  // due: CLOCK_MONOTONIC, ms
std::mutex g_mu;
std::vector<Job> &g_jobs = *new std::vector<Job>;  // never destroyed: the thread runs until the process is gone
sem_t g_wake;
bool g_go = false, g_wanted = false;  // g_mu
std::atomic<void (*)()> g_request{nullptr};

double now_ms() { timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }

// A thread with every signal blocked that is not Darling's
template <typename F> std::thread native_thread(F f) {
    sigset_t all, old;
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &old);
    std::thread t([f = std::move(f)] { g_non_darling_thread = true; f(); });
    pthread_sigmask(SIG_SETMASK, &old, nullptr);
    return t;
}

void loop() {
    std::vector<Job> due;
    for (;;) {
        double next = -1;
        {
            std::lock_guard l(g_mu);
            for (const Job &j : g_jobs) if (next < 0 || j.due < next) next = j.due;
        }
        if (next < 0) sem_wait(&g_wake);
        else {
            const timespec t{(time_t)(next / 1e3), (long)((next - (double)(time_t)(next / 1e3) * 1e3) * 1e6)};
            sem_clockwait(&g_wake, CLOCK_MONOTONIC, &t);
        }
        while (sem_trywait(&g_wake) == 0) {}  // requests sent meanwhile: served once for all
        if (auto *fn = g_request.exchange(nullptr)) fn();
        const double now = now_ms();
        {
            std::lock_guard l(g_mu);
            // what is due within half a second too: one wake-up for both
            for (size_t i = 0; i < g_jobs.size();)
                if (g_jobs[i].due <= now + 500 && next >= 0 && next <= now) { due.push_back(std::move(g_jobs[i])); g_jobs.erase(g_jobs.begin() + i); }
                else i++;
        }
        for (Job &j : due) {
            const double ms = j.run();
            if (ms < 0) continue;
            j.due = now_ms() + ms;
            std::lock_guard l(g_mu);
            g_jobs.push_back(std::move(j));
        }
        due.clear();
    }
}
}  // namespace

__attribute__((constructor)) static void helper_init() { sem_init(&g_wake, 0, 0); }

static void start_locked() {
    static bool started = false;
    if (g_go && g_wanted && !started) native_thread(loop).detach(), started = true;
}
void helper_start() {
    std::lock_guard l(g_mu);
    g_wanted = true;
    start_locked();
}

// Until the process calls this it has no helper thread (share_start_pages needs it to have one thread); what was given to
// it waits.
void helper_go() {
    std::lock_guard l(g_mu);
    g_go = true;
    start_locked();
}

// Runs job on the helper thread in ms milliseconds, and again as many after that as it returns; < 0: that was the last.
void helper_job(double ms, std::function<double()> job) {
    {
        std::lock_guard l(g_mu);
        g_jobs.push_back({now_ms() + ms, std::move(job)});
    }
    helper_start();
    sem_post(&g_wake);
}

// Runs fn on the helper thread now. Async-signal-safe, once helper_start was called.
void helper_request(void (*fn)()) {
    g_request.store(fn);
    sem_post(&g_wake);
}

// Runs fn at the lowest priority and waits for it. On the helper thread only.
void helper_low(const std::function<void()> &fn) {
    native_thread([&fn] {
        setpriority(PRIO_PROCESS, (id_t)syscall(SYS_gettid), 19);
        fn();
    }).join();
}
}  // namespace a64
