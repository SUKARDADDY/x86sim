// GitHub issue #846: jumps out of signal handlers. setjmp and sigsetjmp(buf, 1) save the signal mask and longjmp puts it
// back; _setjmp and sigsetjmp(buf, 0) don't. Prints "ok" or "FAIL" per case.
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static sigjmp_buf jb, outer;
static volatile int hits, failed;
static void check(const char* name, int ok) { printf("%s %s\n", ok ? "ok  " : "FAIL", name); fflush(stdout); failed |= !ok; }
static int blocked(int sig) { sigset_t s; pthread_sigmask(SIG_BLOCK, NULL, &s); return sigismember(&s, sig); }
static void unblock(int sig) { sigset_t s; sigemptyset(&s); sigaddset(&s, sig); pthread_sigmask(SIG_UNBLOCK, &s, NULL); }
static void on(int sig, void (*h)(int), int flags) { struct sigaction a; memset(&a, 0, sizeof a); a.sa_handler = h; a.sa_flags = flags; sigaction(sig, &a, NULL); }
static void with_mask(int s) { hits++; siglongjmp(jb, s); }
static void plain(int s) { hits++; longjmp(jb, s); }
static void no_mask(int s) { hits++; _longjmp(jb, s); }
static void opened(int s) { hits++; unblock(s); _longjmp(jb, s); }
static __attribute__((noinline)) void hit(int sig) {
	if (sig == SIGILL) __asm__ volatile(".long 0");
	else if (sig == SIGSEGV) *(volatile int*) 8 = 1;
	else raise(sig);
}
static void inner(int s) { hits++; (void) s; siglongjmp(outer, 7); }
static void nests(int s) { hits++; (void) s; raise(SIGUSR2); hits = 1000; }
static void inside(int s) { jmp_buf in; (void) s; if (!_setjmp(in)) _longjmp(in, 1); hits++; }
static int compare(const void* a, const void* b) {
	static int n;
	if (n++ % 3 == 0 && !sigsetjmp(jb, 1)) hit(SIGILL);  // recovered inside a callback of qsort
	return *(const int*) a - *(const int*) b;
}

int main(void) {
	static const struct { const char* name; int sig; void (*h)(int); int flags; } again[] = {
		{"SIGILL siglongjmp", SIGILL, with_mask, 0}, {"SIGSEGV siglongjmp", SIGSEGV, with_mask, 0}, {"SIGUSR1 siglongjmp", SIGUSR1, with_mask, 0},
		{"SIGILL longjmp", SIGILL, plain, 0}, {"SIGSEGV longjmp", SIGSEGV, plain, 0}, {"SIGUSR1 longjmp", SIGUSR1, plain, 0},
		{"SIGILL unblocked, _longjmp", SIGILL, opened, 0}, {"SIGSEGV unblocked, _longjmp", SIGSEGV, opened, 0},
		{"SIGILL on the alternate stack", SIGILL, with_mask, SA_ONSTACK}, {"SIGSEGV on the alternate stack", SIGSEGV, with_mask, SA_ONSTACK},
	};
	stack_t ss = {.ss_sp = malloc(1 << 17), .ss_size = 1 << 17};
	sigaltstack(&ss, NULL);
	for (unsigned k = 0; k < sizeof again / sizeof *again; k++) {
		on(again[k].sig, again[k].h, again[k].flags);
		hits = 0;
		for (volatile int i = 0; i < 3; i++)
			if (!(again[k].h == plain ? setjmp(jb) : sigsetjmp(jb, 1))) hit(again[k].sig);
		check(again[k].name, hits == 3 && !blocked(again[k].sig));
	}
	static const int left[] = {SIGILL, SIGSEGV, SIGUSR1};
	for (int k = 0; k < 3; k++) {
		on(left[k], no_mask, 0);
		if (!(k == 1 ? sigsetjmp(jb, 0) : _setjmp(jb))) hit(left[k]);
		check("without the mask the signal stays blocked", blocked(left[k]));
		unblock(left[k]);
	}
	sigset_t usr1; sigemptyset(&usr1); sigaddset(&usr1, SIGUSR1);
	pthread_sigmask(SIG_BLOCK, &usr1, NULL);
	on(SIGSEGV, with_mask, 0);
	if (!sigsetjmp(jb, 1)) { unblock(SIGUSR1); hit(SIGSEGV); }
	check("the mask is the one sigsetjmp saved", blocked(SIGUSR1));
	unblock(SIGUSR1);
	on(SIGUSR1, nests, 0); on(SIGUSR2, inner, 0);
	hits = 0;
	for (volatile int i = 0; i < 3; i++) if (!sigsetjmp(outer, 1)) raise(SIGUSR1);
	check("out of two handlers at once", hits == 6 && !blocked(SIGUSR1) && !blocked(SIGUSR2));
	on(SIGUSR1, inside, 0); hits = 0; raise(SIGUSR1); raise(SIGUSR1);
	check("a jump that stays in the handler", hits == 2);
	int v[200]; for (int i = 0; i < 200; i++) v[i] = i * 7919 % 200;
	on(SIGILL, with_mask, 0); qsort(v, 200, sizeof *v, compare);
	int sorted = 1; for (int i = 0; i < 200; i++) sorted &= v[i] == i;
	check("recovered inside a callback of a library function", sorted);
	hits = 0;
	for (volatile int i = 0; i < 20000; i++) if (!sigsetjmp(jb, 1)) raise(SIGILL);
	check("20000 times", hits == 20000);
	puts(failed ? "sigjmp FAILED" : "sigjmp ok");
	return failed;
}
