// x86Sim (GitHub issue #231, its "fatal native fault" in libarm64jit's dyld_scan_step, guest pc dyld_sim+0x24840):
// dlopen's scan of the loaded images must do what dyld_sim's own code does with an image whose mach header is not a
// valid one, never fault in native code. libarm64jit's native loader scan (dyldsim.cpp, Speed 28 / Perf 3) walked
// the load commands of every dylib it met for its install name, without bounds and before comparing the path.
// Cases (argument; default: both, in this order):
//   garbage   the image's header says 0x7fffffff load commands, the first one 0x7ff00000 bytes long. dyld walks load
//             commands within sizeofcmds and stops at a malformed one: the second dlopen of the image's path must
//             give the first one's handle (as Apple's dyld_sim: X86SIM_A64_DYLD_SCAN=0)
//   noaccess  the header's page is PROT_NONE: dyld's own code reads it (another path variant's install name) and
//             faults; that fault must reach this process's handler as a guest signal, as with Apple's dyld_sim
// Each case loads its own copy of the library (dyldscan-<case>.dylib in $TMPDIR, copied from gcsuspend-lib.dylib next
// to the executable), so the scan meets that loader for the first time after its header changed.
// Prints "dyldscan: ok" and exits 0. Before the fix the translator killed it ("fatal native fault (rip not in JIT
// code)", native #0 in dyld_scan_step). A fault anywhere else: exit 3.
// Built on Linux like the other probes (build/mac-build-arm64-tests.sh); run: tests/arm64/run.sh dyldscan.sim
#include <dlfcn.h>
#include <fcntl.h>
#include <mach-o/loader.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/ucontext.h>
#include <unistd.h>

static const char *volatile g_case = "";
static void *volatile g_noaccess_mh;

static void on_fault(int sig, siginfo_t *si, void *ctx) {
    // not async-signal-safe (dladdr, printf), but the process ends here
    const unsigned long pc = ((ucontext_t *)ctx)->uc_mcontext->__ss.__pc;
    Dl_info di = {0};
    dladdr((void *)pc, &di);
    const char *img = di.dli_fname ? strrchr(di.dli_fname, '/') : NULL;
    img = img ? img + 1 : "?";
    // dyld_sim's image name is /usr/lib/dyld (its LC_ID_DYLIB)
    if (!strcmp(g_case, "noaccess") && !strcmp(img, "dyld") && (unsigned long)si->si_addr - (unsigned long)g_noaccess_mh < 0x4000) {
        printf("dyldscan: noaccess: signal %d in dyld_sim at %#lx reading the header, as Apple's dyld\ndyldscan: ok\n", sig,
               pc - (unsigned long)di.dli_fbase);
        fflush(stdout);
        _exit(0);
    }
    fprintf(stderr, "dyldscan: FAIL: %s: signal %d at pc %s+%#lx addr %p\n", g_case, sig, img,
            pc - (unsigned long)di.dli_fbase, si->si_addr);
    _exit(3);
}

static int copy(const char *from, const char *to) {
    int in = open(from, O_RDONLY), out = open(to, O_WRONLY | O_CREAT | O_TRUNC, 0755);
    if (in < 0 || out < 0) return -1;
    char buf[16384];
    ssize_t n;
    while ((n = read(in, buf, sizeof buf)) > 0)
        if (write(out, buf, (size_t)n) != n) return -1;
    close(in), close(out);
    return n < 0 ? -1 : 0;
}

static int run(const char *dir, const char *name) {
    char src[1024], path[1024];
    snprintf(src, sizeof src, "%s/gcsuspend-lib.dylib", dir);
    snprintf(path, sizeof path, "%s/dyldscan-%s.dylib", getenv("TMPDIR") ? getenv("TMPDIR") : "/tmp", name);
    if (copy(src, path)) { fprintf(stderr, "dyldscan: cannot copy %s to %s\n", src, path); return 1; }
    void *h = dlopen(path, RTLD_NOW);
    void *sym = h ? dlsym(h, "gcsuspend_lib_mix") : NULL;
    Dl_info di;
    if (!sym || !dladdr(sym, &di)) { fprintf(stderr, "dyldscan: %s: dlopen: %s\n", name, dlerror()); return 1; }
    struct mach_header_64 *mh = (struct mach_header_64 *)di.dli_fbase;
    g_case = name, g_noaccess_mh = mh;
    const size_t pg = (size_t)getpagesize();
    struct mach_header_64 saved_mh;
    struct load_command saved_lc;
    if (!strcmp(name, "garbage")) {
        if (mprotect(mh, pg, PROT_READ | PROT_WRITE)) { perror("dyldscan: mprotect rw"); return 1; }
        struct load_command *lc = (struct load_command *)(mh + 1);
        saved_mh = *mh, saved_lc = *lc;
        mh->ncmds = 0x7fffffff;
        lc->cmd = 0x7fffffff;
        lc->cmdsize = 0x7ff00000;
    } else if (mprotect(mh, pg, PROT_NONE)) {
        perror("dyldscan: mprotect none");
        return 1;
    }
    void *again = dlopen(path, RTLD_NOW);
    if (!strcmp(name, "garbage")) {
        *mh = saved_mh, *(struct load_command *)(mh + 1) = saved_lc;
    }
    mprotect(mh, pg, PROT_READ | PROT_EXEC);
    unlink(path);
    if (again != h) { fprintf(stderr, "dyldscan: %s: second dlopen gave %p, first %p (%s)\n", name, again, h, dlerror()); return 1; }
    dlclose(again);
    dlclose(h);
    printf("dyldscan: %s ok\n", name);
    return 0;
}

int main(int argc, char **argv) {
    struct sigaction sa = {0};
    sa.sa_sigaction = on_fault;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGSEGV, &sa, NULL);
    sigaction(SIGBUS, &sa, NULL);
    char dir[1024];
    snprintf(dir, sizeof dir, "%s", argv[0]);
    char *slash = strrchr(dir, '/');
    if (slash) *slash = 0; else strcpy(dir, ".");
    const char *cases[] = {"garbage", "noaccess"};
    for (int i = 0; i < 2; i++)
        if ((argc < 2 || !strcmp(argv[1], cases[i])) && run(dir, cases[i])) return 1;
    printf("dyldscan: ok\n");
    return 0;
}
