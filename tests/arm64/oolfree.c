// tests/arm64/oolfree.c (GitHub issue #885): freeing memory that the kernel handed out never takes a neighbour with it. A page is 16K for the
// guest, so it frees whole 16K pages; Darling maps such memory (vm_read's copy, a message's out-of-line data) in 4K pages, often right below
// something else of the process.
//   vm_read:  64 small copies; every other one is freed as a whole page, the rest must still be there
//   kevent:   the same with the out-of-line data of messages that kevent64 receives (as libdispatch and libxpc do)
//   kqueue:   a thread that has waited in a kqueue waits again after its neighbour was freed (the array for its events was gone: a crash in
//             linux_machport_wait_exit)
// Usage: oolfree.sim [vm_read|kevent|kqueue]. One line per check; exit status: the number of BAD lines.
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/event.h>
#include <sys/wait.h>
#include <unistd.h>

enum { N = 64 };
extern vm_size_t vm_page_size;
static int bad;
static void line(int ok, const char *what, int lost, int of) { printf("%s %-8s %d of %d neighbours lost\n", ok ? "ok " : "BAD", what, lost, of); fflush(stdout); bad += !ok; }
static size_t whole(size_t n) { return (n + vm_page_size - 1) & ~(vm_page_size - 1); }

static int intact(vm_address_t a, int k) {
    unsigned char b[100]; vm_size_t n = 0;
    if (vm_read_overwrite(mach_task_self(), a, sizeof b, (vm_address_t)b, &n) != KERN_SUCCESS || n != sizeof b) return 0;
    for (int i = 0; i < 100; i++) if (b[i] != (unsigned char)(k + i)) return 0;
    return 1;
}
static void fill(unsigned char *b, int k) { for (int i = 0; i < 100; i++) b[i] = (unsigned char)(k + i); }
static vm_address_t copy_of(int k) {
    unsigned char b[100]; vm_offset_t d = 0; mach_msg_type_number_t n = 0; fill(b, k);
    return vm_read(mach_task_self(), (vm_address_t)b, sizeof b, &d, &n) == KERN_SUCCESS ? d : 0;
}
static void check(const char *what, vm_address_t *d) {
    int lost = 0, of = 0;
    for (int k = 0; k < N; k++) if (!d[k]) { printf("BAD %-8s no data\n", what); bad++; return; }
    for (int k = 0; k < N; k += 2) vm_deallocate(mach_task_self(), d[k], whole(100));
    for (int k = 1; k < N; k += 2) of++, lost += !intact(d[k], k);
    line(lost == 0, what, lost, of);
}

typedef struct { mach_msg_header_t h; mach_msg_body_t b; mach_msg_ool_descriptor_t d; } ool_send;
typedef struct { ool_send m; mach_msg_max_trailer_t t; } ool_rcv;
static mach_port_t port(void) { mach_port_t p; mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &p); mach_port_insert_right(mach_task_self(), p, p, MACH_MSG_TYPE_MAKE_SEND); return p; }
static void send_ool(mach_port_t p, int k) {
    unsigned char b[100]; fill(b, k); ool_send m = { { MACH_MSGH_BITS_COMPLEX | MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0), sizeof m, p, 0, 0, 1 }, { 1 }, { b, 0, MACH_MSG_VIRTUAL_COPY, 0, MACH_MSG_OOL_DESCRIPTOR, sizeof b } };
    mach_msg(&m.h, MACH_SEND_MSG, sizeof m, 0, 0, 0, 0);
}
static void by_kevent(void) {
    vm_address_t d[N] = {0}; const mach_port_t p = port(); const int kq = kqueue(); static ool_rcv r; struct kevent64_s e, o; const struct timespec t = { 5, 0 };
    EV_SET64(&e, p, EVFILT_MACHPORT, EV_ADD, MACH_RCV_MSG, 0, 0, (uint64_t)&r, sizeof r);
    for (int k = 0; k < N; k++) {
        send_ool(p, k);
        if (kevent64(kq, k ? 0 : &e, k ? 0 : 1, &o, 1, 0, &t) == 1 && o.filter == EVFILT_MACHPORT && r.m.h.msgh_id == 1) d[k] = (vm_address_t)r.m.d.address;
        memset(&r, 0, sizeof r);
    }
    check("kevent", d);
}

static int waiter_kq, go[2], back[2];
static mach_port_t waiter_port;
static void change(struct kevent64_s *e, ool_rcv *r) { EV_SET64(e, waiter_port, EVFILT_MACHPORT, EV_ADD, MACH_RCV_MSG, 0, 0, (uint64_t)r, sizeof *r); }
static void *waiter(void *a) {
    static ool_rcv r[2]; struct kevent64_s e, o; const struct timespec t = { 0, 1000000 }; char c = 1;
    change(&e, &r[0]); kevent64(waiter_kq, &e, 1, &o, 1, 0, &t);
    write(back[1], &c, 1); read(go[0], &c, 1);
    // the message comes in while the change is made: the event is found outside of the kqueue's descriptor and goes into the array from there
    for (int i = 1; i < 9; i++) { send_ool(waiter_port, i); change(&e, &r[i & 1]); kevent64(waiter_kq, &e, 1, &o, 1, 0, &t); }
    write(back[1], &c, 1);
    return a;
}
static void by_kqueue(void) {
    pthread_t th; char c = 1;
    waiter_port = port(); waiter_kq = kqueue(); pipe(go); pipe(back);
    pthread_create(&th, 0, waiter, 0); read(back[0], &c, 1);
    vm_address_t d[8]; for (int k = 0; k < 8; k++) d[k] = copy_of(k);
    for (int k = 0; k < 8; k++) vm_deallocate(mach_task_self(), d[k], whole(100));
    write(go[1], &c, 1); read(back[0], &c, 1);
}
static void by_vm_read(void) { vm_address_t d[N]; for (int k = 0; k < N; k++) d[k] = copy_of(k); check("vm_read", d); }

// in a process of its own: what is freed too much may be anything
static void run(const char *what, void (*f)(void), int rounds) {
    int died = 0, lost = 0;
    for (int i = 0; i < rounds; i++) {
        const pid_t pid = fork();
        if (pid == 0) { f(); _exit(bad); }
        int st = 0, k = 0; while (k++ < 300 && waitpid(pid, &st, WNOHANG) != pid) usleep(10000);
        if (k > 300) { kill(pid, SIGKILL); waitpid(pid, &st, 0); }
        if (WIFEXITED(st)) lost += WEXITSTATUS(st) != 0; else died++;
    }
    printf("%s %-8s %d of %d processes died or hung\n", died ? "BAD" : "ok ", what, died, rounds); fflush(stdout);
    bad += died || lost;
}

int main(int argc, char **argv) {
    const char *w = argc > 1 ? argv[1] : "";
    if (!*w || !strcmp(w, "vm_read")) run("vm_read", by_vm_read, 1);
    if (!*w || !strcmp(w, "kevent")) run("kevent", by_kevent, 1);
    if (!*w || !strcmp(w, "kqueue")) run("kqueue", by_kqueue, 6);
    return bad;
}
