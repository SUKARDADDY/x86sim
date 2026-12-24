// Run: tests/arm64/run.sh tests/arm64/smallstack.sim   (PASS / FAIL)
// Threads that ask for a small stack: guest calls nested as deep as that stack allows on iOS (16-byte frames), with a
// libc call at the bottom. The translator keeps 16 bytes a call on the native stack, which has the size the app asked for.
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
long deep(long n, long (*leaf)(void));
__asm__(".globl _deep\n.p2align 2\n_deep:\n stp x29, x30, [sp, #-16]!\n mov x29, sp\n cbz x0, 1f\n sub x0, x0, #1\n bl _deep\n"
        " add x0, x0, #1\n ldp x29, x30, [sp], #16\n ret\n1:\n blr x1\n ldp x29, x30, [sp], #16\n ret\n");
static long leaf(void) { char b[64]; snprintf(b, sizeof b, "%d %s", 42, "x"); void *p = malloc(100); free(p); return (long)strlen(b); }
struct arg { long n, got; };
static void *fn(void *p) { struct arg *a = p; for (int i = 0; i < 50; i++) a->got = deep(a->n, leaf); return 0; }
int main(void) {
    int bad = 0;
    for (size_t kb = 16; kb <= 512; kb *= 2)
        for (int part = 1; part <= 3; part++) {
            struct arg a = {(long)(kb << 10) / 16 * part / 4, 0};
            pthread_attr_t at; pthread_t t; pthread_attr_init(&at);
            if (pthread_attr_setstacksize(&at, kb << 10) || pthread_create(&t, &at, fn, &a)) { puts("create failed"); bad++; continue; }
            pthread_join(t, 0);
            const int ok = a.got == a.n + 4;
            printf("%3zu KB, %5ld calls deep: %s\n", kb, a.n, ok ? "ok" : "WRONG"); fflush(stdout);
            bad += !ok;
        }
    puts(bad ? "FAIL" : "PASS");
    return bad != 0;
}
