// tests/arm64/sigblock.c: a signal's handler runs although its thread waits in a system call, or is just about to. For each blocking call a fork child
// installs a handler, says so and makes the call, which nothing else ends; its parent signals it at once ("before": mostly between translated
// code and the wait) or 30 ms later ("inside"), with and without SA_RESTART. Expected everywhere: the handler runs. What the call does then is
// printed for "inside": E returned EINTR, r returned something else, b still waits (restarted); the last column is what XNU does.
// Known difference: Darling's kevent goes on waiting after the handler.
// Then, under a timer signal every 500 us with SA_RESTART: posix_spawn of a missing program always says so, and read gets every byte; and a
// handler that jumps out of a waiting read and mach_msg.
// Usage: sigblock.sim [rounds [call...]] (default 40 rounds, all calls). Exit status: the number of lines that differ.
#include <errno.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <poll.h>
#include <pthread.h>
#include <semaphore.h>
#include <setjmp.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/event.h>
#include <sys/file.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern int __ulock_wait(uint32_t op, void *addr, uint64_t value, uint32_t timeout);
static int out, lockfd;
static char lockpath[128];
static void on_usr1(int sig) { (void)sig; write(out, "h", 1); }

static int c_read(void) { int p[2]; char c; pipe(p); return (int)read(p[0], &c, 1); }
static int c_write(void) {
    int p[2]; static char b[4096]; pipe(p);
    fcntl(p[1], F_SETFL, O_NONBLOCK); while (write(p[1], b, sizeof b) > 0) {} while (write(p[1], b, 1) > 0) {} fcntl(p[1], F_SETFL, 0);
    write(out, "x", 1); return (int)write(p[1], b, 1);
}
static int c_recv(void) { int p[2]; char c; socketpair(AF_UNIX, SOCK_STREAM, 0, p); return (int)recv(p[0], &c, 1, 0); }
static int c_accept(void) {
    struct sockaddr_un a = { .sun_family = AF_UNIX }; int s = socket(AF_UNIX, SOCK_STREAM, 0);
    snprintf(a.sun_path, sizeof a.sun_path, "/tmp/sb.%d", getpid()); bind(s, (struct sockaddr *)&a, sizeof a); listen(s, 1); unlink(a.sun_path);
    return accept(s, 0, 0);
}
static int c_select(void) { int p[2]; pipe(p); fd_set f; FD_ZERO(&f); FD_SET(p[0], &f); return select(p[0] + 1, &f, 0, 0, 0); }
static int c_pselect(void) { int p[2]; pipe(p); fd_set f; FD_ZERO(&f); FD_SET(p[0], &f); return pselect(p[0] + 1, &f, 0, 0, 0, 0); }
static int c_poll(void) { int p[2]; pipe(p); struct pollfd f = { p[0], POLLIN, 0 }; return poll(&f, 1, -1); }
static int c_kevent(void) { int p[2], k = kqueue(); pipe(p); struct kevent e, o; EV_SET(&e, p[0], EVFILT_READ, EV_ADD, 0, 0, 0); return kevent(k, &e, 1, &o, 1, 0); }
static int c_wait4(void) { pid_t g = fork(); if (!g) { sleep(6); _exit(0); } write(out, "x", 1); int s; return wait4(g, &s, 0, 0); }
static int c_nanosleep(void) { struct timespec t = { 6, 0 }; return nanosleep(&t, 0); }
static int c_sem_wait(void) { char n[32]; snprintf(n, sizeof n, "/sb%d", getpid()); sem_t *s = sem_open(n, O_CREAT, 0600, 0); sem_unlink(n); write(out, "x", 1); return sem_wait(s); }
static int c_fcntl(void) { struct flock l = { .l_type = F_WRLCK, .l_whence = SEEK_SET }; int fd = open(lockpath, O_RDWR); return fcntl(fd, F_SETLKW, &l); }
static int c_flock(void) { int fd = open(lockpath, O_RDWR); return flock(fd, LOCK_EX); }
static int c_ulock(void) { static uint32_t v = 1; int r = __ulock_wait(1, &v, 1, 0); return r; }
static int c_mach_msg(void) {
    mach_port_t p; struct { mach_msg_header_t h; char b[256]; } m; mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &p);
    write(out, "x", 1); mach_msg(&m.h, MACH_RCV_MSG, 0, sizeof m, p, 0, 0); return 0;
}
static int c_mach_timed(void) {
    mach_port_t p; struct { mach_msg_header_t h; char b[256]; } m; mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &p);
    write(out, "x", 1); mach_msg(&m.h, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof m, p, 6000, 0); return 0;
}
static int c_semaphore(void) { semaphore_t s; semaphore_create(mach_task_self(), &s, 0, 0); write(out, "x", 1); semaphore_wait(s); return 0; }
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER; static pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
static int c_cond(void) { pthread_mutex_lock(&mu); pthread_cond_wait(&cv, &mu); return 0; }
static void *holder(void *a) { sigset_t s; sigfillset(&s); pthread_sigmask(SIG_BLOCK, &s, 0); pthread_mutex_lock(&mu); write(*(int *)a, "m", 1); sleep(6); return 0; }
static int c_mutex(void) { int p[2]; char c; pthread_t t; pipe(p); pthread_create(&t, 0, holder, &p[1]); read(p[0], &c, 1); write(out, "x", 1); pthread_mutex_lock(&mu); return 0; }

// ready: the call says itself when it is set up; the calls' results after the handler without / with SA_RESTART on XNU
static const struct { const char *name; int (*call)(void); int ready; char xnu[3]; } calls[] = {
    {"read", c_read, 0, "Eb"}, {"write", c_write, 1, "Eb"}, {"recv", c_recv, 0, "Eb"}, {"accept", c_accept, 0, "Eb"}, {"select", c_select, 0, "EE"},
    {"pselect", c_pselect, 0, "EE"}, {"poll", c_poll, 0, "EE"}, {"kevent", c_kevent, 0, "EE"}, {"wait4", c_wait4, 1, "Eb"},
    {"nanosleep", c_nanosleep, 0, "EE"}, {"sem_wait", c_sem_wait, 1, "EE"}, {"fcntl-lock", c_fcntl, 0, "Eb"}, {"flock", c_flock, 0, "Eb"},
    {"ulock_wait", c_ulock, 0, "EE"}, {"mach_msg", c_mach_msg, 1, "bb"}, {"mach_msg-timeout", c_mach_timed, 1, "bb"},
    {"semaphore_wait", c_semaphore, 1, "rr"}, {"cond_wait", c_cond, 0, "rr"}, {"mutex_lock", c_mutex, 1, "bb"},
};

static int next(int fd, int ms) { struct pollfd p = { fd, POLLIN, 0 }; char c; return poll(&p, 1, ms) == 1 && read(fd, &c, 1) == 1 ? c : 0; }

// one round: 'H' the handler did not run within 2 s, else what the call did (0: not looked at)
static int one(int k, int restart, int inside) {
    int p[2]; pipe(p);
    const pid_t pid = fork();
    if (pid == 0) {
        close(p[0]); out = p[1];
        struct sigaction a = { .sa_flags = restart ? SA_RESTART : 0 }; a.sa_handler = on_usr1; sigaction(SIGUSR1, &a, 0);
        if (!calls[k].ready) write(out, "x", 1);
        errno = 0; const int r = calls[k].call();
        write(out, r < 0 && errno == EINTR ? "E" : "r", 1);
        for (;;) sleep(1);
    }
    close(p[1]);
    int res = 0, c = next(p[0], 5000);
    if (c != 'x') res = '?';
    else {
        if (inside) usleep(30000);
        kill(pid, SIGUSR1);
        c = next(p[0], 2000);
        if (c != 'h') res = 'H';
        else if (inside) { c = next(p[0], 150); res = c ? c : 'b'; }
    }
    kill(pid, SIGKILL); int st; waitpid(pid, &st, 0); close(p[0]);
    return res;
}

static volatile int ticks; static sigjmp_buf out_of;
static void on_alrm(int sig) { (void)sig; ticks++; }
static void on_jump(int sig) { (void)sig; siglongjmp(out_of, 1); }
static void every(int us, void (*h)(int)) {
    struct sigaction a = { .sa_flags = SA_RESTART }; a.sa_handler = h; sigaction(SIGALRM, &a, 0);
    struct itimerval t = { { 0, h == on_alrm ? us : 0 }, { 0, us } }; setitimer(ITIMER_REAL, &t, 0);
}
static int line(int ok, const char *what, int n, int of) { printf("%s %-16s %d of %d\n", ok ? "ok " : "BAD", what, n, of); fflush(stdout); return !ok; }
static int more(void) {
    int bad = 0, n = 0, p[2]; char *args[] = { "x", 0 }; extern char **environ;
    every(500, on_alrm);
    for (int i = 0; i < 40; i++) { pid_t g; n += posix_spawn(&g, "/nonexistent/x", 0, 0, args, environ) == ENOENT; }
    bad += line(n == 40 && ticks > 0, "spawn-missing", n, 40);
    every(0, on_alrm); pipe(p); const pid_t w = fork();
    if (w == 0) { for (int i = 0; i < 300; i++) { unsigned char b[64]; memset(b, i, sizeof b); usleep(700); write(p[1], b, sizeof b); } _exit(0); }
    close(p[1]); every(500, on_alrm); ticks = 0; n = 0;
    for (;;) { unsigned char b[50]; const long r = read(p[0], b, sizeof b); if (r <= 0) { if (r < 0) n = -errno; break; } for (long i = 0; i < r; i++) n += b[i] == (unsigned char)((n) / 64); }
    bad += line(n == 300 * 64 && ticks > 0, "read-under-timer", n, 300 * 64);
    every(0, on_alrm); int st; while (waitpid(w, &st, 0) < 0 && errno == EINTR) {}
    for (int k = 0; k < 2; k++) {
        volatile int jumped = 0;
        for (volatile int i = 0; i < 10; i++) if (sigsetjmp(out_of, 1) == 0) { every(20000, on_jump); k ? c_mach_msg() : c_read(); } else jumped++;
        bad += line(jumped == 10, k ? "jump-mach_msg" : "jump-read", jumped, 10);
    }
    return bad;
}

int main(int argc, char **argv) {
    const int rounds = argc > 1 ? atoi(argv[1]) : 40; int differ = 0;
    snprintf(lockpath, sizeof lockpath, "/tmp/sigblock.%d", getpid()); lockfd = open(lockpath, O_CREAT | O_RDWR, 0600);
    struct flock l = { .l_type = F_WRLCK, .l_whence = SEEK_SET }; 
    for (int k = 0; k < (int)(sizeof calls / sizeof *calls); k++) {
        int want = argc < 3; for (int i = 2; i < argc; i++) want |= !strcmp(argv[i], calls[k].name);
        if (!want) continue;
        if (calls[k].call == c_fcntl) fcntl(lockfd, F_SETLK, &l); else if (calls[k].call == c_flock) { l.l_type = F_UNLCK; fcntl(lockfd, F_SETLK, &l); flock(lockfd, LOCK_EX); }
        int hung[2] = {0}, n[2] = {0}; char got[2][4] = {"", ""};
        for (int r = 0; r < 2; r++) {
            for (; n[r] < rounds && hung[r] < 2; n[r]++) hung[r] += one(k, r, 0) != 0;
            for (int i = 0; i < 3; i++) got[r][i] = (char)one(k, r, 1);
        }
        int ok = !hung[0] && !hung[1]; for (int r = 0; r < 2; r++) for (int i = 0; i < 3; i++) ok &= got[r][i] == calls[k].xnu[r];
        differ += !ok;
        printf("%s %-16s before: %d/%d, SA_RESTART %d/%d without the handler | inside: %.3s, SA_RESTART %.3s | XNU %c %c\n", ok ? "ok " : "BAD", calls[k].name,
               hung[0], n[0], hung[1], n[1], got[0], got[1], calls[k].xnu[0], calls[k].xnu[1]);
        fflush(stdout);
    }
    int all = argc < 3; for (int i = 2; i < argc; i++) all |= !strcmp(argv[i], "more");
    if (all) { out = open("/dev/null", O_WRONLY); differ += more(); }
    unlink(lockpath); printf("sigblock: %d calls differ\n", differ); return differ;
}
