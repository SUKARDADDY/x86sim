// The order of pthread key destructors at a thread's exit: dynamic keys (pthread_key_create) before static ones
// (pthread_key_init_np), as libpthread's _pthread_tsd_cleanup_new runs them. dyld counts on it: the destructors of C++
// thread_local objects hang off a dynamic key, their storage may be freed through a static one.
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern int pthread_key_init_np(int key, void (*destructor)(void *));

enum { kStaticKey = 250 };  // a static key nothing in libSystem uses
static char order[32];
static void static_dtor(void *v) { (void)v; strlcat(order, " static", sizeof order); }
static void dynamic_dtor(void *v) { (void)v; strlcat(order, " dynamic", sizeof order); }

static pthread_key_t dynamic_key;
static void *thread_main(void *arg) {
    (void)arg;
    uintptr_t tsd;
    __asm__("mrs %0, TPIDRRO_EL0" : "=r"(tsd));
    ((void **)(tsd & ~7ul))[kStaticKey] = (void *)1;  // _pthread_setspecific_direct()
    pthread_setspecific(dynamic_key, (void *)2);
    return NULL;
}

int main(void) {
    pthread_t t;
    if (pthread_key_init_np(kStaticKey, static_dtor) || pthread_key_create(&dynamic_key, dynamic_dtor)) return 2;
    pthread_create(&t, NULL, thread_main, NULL);
    pthread_join(t, NULL);
    printf("key destructors ran:%s (want: dynamic static)\n", order);
    return strcmp(order, " dynamic static") != 0;
}
