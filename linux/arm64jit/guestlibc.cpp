// Speed 6: arm64 versions of the hottest pure libsystem_platform exports, run as guest code under the JIT instead of
// an svc to Darling's x86 libsystem. An svc round trip costs ~40-60 ns (leaves the JIT's run loop, X86SIM_A64_SVCBENCH);
// these take ~5-15 ns for typical short strings. memmove, bzero and memset hand sizes above 1 KB to the native function (the
// `svc #0` in their code is patched to that thunk). An app calls these 2 to 5 million times in its first 14 s: 5 to 15 ms.
// 16 bytes at a time: cmeq + shrn #4 gives a 64-bit mask with 4 bits per byte. Its lowest set bit is found with sub / bic / clz,
// not rbit / clz, in the functions with short results: the translator writes rbit out in shifts and masks.
// Sources: tests/arm64/guestlibc/*.s (llvm-mc -triple=aarch64), at most kGuestFnWords each. X86SIM_A64_GUEST_LIBC=0 keeps every one
// native; X86SIM_A64_GUESTLIB_TEST=1 compares them with glibc and exits.
#include "a64.h"
#include "guest_strings.h"
#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <functional>
#include <sys/mman.h>
#include <utility>
#include <vector>

namespace a64 {

static const uint32_t kMemmove[] = {
    0xf100405fu, 0x54000302u, 0x8b020029u, 0x8b02000au, 0x361800c2u, 0xf9400028u, 0xf85f8129u, 0xf9000008u,
    0xf81f8149u, 0xd65f03c0u, 0x361000c2u, 0xb9400028u, 0xb85fc129u, 0xb9000008u, 0xb81fc149u, 0xd65f03c0u,
    0xb4000102u, 0x39400028u, 0x385ff129u, 0x36080062u, 0x39400421u, 0x39000401u, 0x39000008u, 0x381ff149u,
    0xd65f03c0u, 0xf100805fu, 0x54000108u, 0x8b020029u, 0x8b02000au, 0x3dc00020u, 0x3cdf0121u, 0x3d800000u,
    0x3c9f0141u, 0xd65f03c0u, 0xf101005fu, 0x54000108u, 0x8b020029u, 0x8b02000au, 0xad400420u, 0xad7f0d22u,
    0xad000400u, 0xad3f0d42u, 0xd65f03c0u, 0xf110005fu, 0x54000468u, 0x8b020029u, 0x8b02000au, 0xcb010008u,
    0xeb02011fu, 0x54000203u, 0xad7e1524u, 0xad7f1d26u, 0xaa0003e9u, 0xd1010042u, 0xad400420u, 0xad410c22u,
    0x91010021u, 0xad000520u, 0xad010d22u, 0x91010129u, 0xf1010042u, 0x54ffff28u, 0xad3e1544u, 0xad3f1d46u,
    0xd65f03c0u, 0xad401424u, 0xad411c26u, 0xd1010042u, 0xad7f0520u, 0xad7e0d22u, 0xd1010129u, 0xad3f0540u,
    0xad3e0d42u, 0xd101014au, 0xf1010042u, 0x54ffff28u, 0xad001404u, 0xad011c06u, 0xd65f03c0u, 0xd4000001u,
    0xd65f03c0u,
};
static const uint32_t kBzero[] = {
    0x8b010009u, 0xf100403fu, 0x540001e2u, 0x36180081u, 0xf900001fu, 0xf81f813fu, 0xd65f03c0u, 0x36100081u,
    0xb900001fu, 0xb81fc13fu, 0xd65f03c0u, 0xb40000a1u, 0x3900001fu, 0x381ff13fu, 0x36080041u, 0x3900041fu,
    0xd65f03c0u, 0xf100803fu, 0x54000082u, 0xa9007c1fu, 0xa93f7d3fu, 0xd65f03c0u, 0xf110003fu, 0x54000128u,
    0x6f00e400u, 0xaa0003e8u, 0xd1008129u, 0xac810100u, 0xeb09011fu, 0x54ffffc3u, 0xad000120u, 0xd65f03c0u,
    0xd4000001u, 0xd65f03c0u,
};
static const uint32_t kMemset[] = {
    0xf100045fu, 0x54000088u, 0x54000043u, 0x39000001u, 0xd65f03c0u, 0x4e010c20u, 0x8b020009u, 0xf100405fu,
    0x54000182u, 0x36180082u, 0xfd000000u, 0xfc1f8120u, 0xd65f03c0u, 0x36100082u, 0xbd000000u, 0xbc1fc120u,
    0xd65f03c0u, 0x7d000000u, 0x7c1fe120u, 0xd65f03c0u, 0xf100805fu, 0x54000082u, 0x3d800000u, 0x3c9f0120u,
    0xd65f03c0u, 0xf110005fu, 0x54000108u, 0xaa0003e8u, 0xd1008129u, 0xac810100u, 0xeb09011fu, 0x54ffffc3u,
    0xad000120u, 0xd65f03c0u, 0xd4000001u, 0xd65f03c0u,
};
static const uint32_t kStrcmp[] = {
    0x39400002u, 0x39400023u, 0x6b03005fu, 0x540003e1u, 0x340003c2u, 0xaa010004u, 0x92402c84u, 0xf13fc09fu,
    0x540002a8u, 0x3dc00000u, 0x3dc00021u, 0x6e218c01u, 0x4e201c21u, 0x4e209821u, 0x0f0c8421u, 0x9e660025u,
    0xb5000085u, 0x91004000u, 0x91004021u, 0x17fffff2u, 0xd10004a4u, 0x8a250085u, 0xdac010a5u, 0xd2800204u,
    0xcb450884u, 0x38646802u, 0x38646823u, 0x4b030040u, 0xd65f03c0u, 0x38401402u, 0x38401423u, 0x7100045fu,
    0x7a432040u, 0x54fffc80u, 0x4b030040u, 0xd65f03c0u,
};

// Perf 15: the next hottest platform calls of a cold Settings launch (strncmp ~820K, memchr ~210K, strchr ~210K;
// strnlen), and os_unfair_lock's uncontended paths
// (~2M lock/unlock calls): one compare-and-swap of the lock word with the owner value libplatform uses (TSD slot 3, the
// thread's mach port, shared by the guest and native TSD); contention, waiters or a foreign owner go native (svc #0).
// Sources: tests/arm64/guestlibc/{strncmp,memchr,strchr,strnlen,unfair_lock,unfair_unlock}.s.
// X86SIM_A64_GUEST_LOCKS=0 keeps the lock functions native.
static const uint32_t kStrncmp[] = {
    0xb4000522u, 0x39400003u, 0x39400024u, 0x6b04007fu, 0x540004e1u, 0x34000483u, 0xaa010004u, 0x92402c84u,
    0xf13fc09fu, 0x54000328u, 0x3dc00000u, 0x3dc00021u, 0x6e218c01u, 0x4e201c21u, 0x4e209821u, 0x0f0c8421u,
    0x9e660025u, 0xb50000c5u, 0x91004000u, 0x91004021u, 0xf1004042u, 0x54fffe28u, 0x14000013u, 0xd10004a4u,
    0x8a250085u, 0xdac010a5u, 0xd2800204u, 0xcb450884u, 0xeb02009fu, 0x54000182u, 0x38646803u, 0x38646824u,
    0x4b040060u, 0xd65f03c0u, 0x38401403u, 0x38401424u, 0x7100047fu, 0x7a442060u, 0x540000a1u, 0xf1000442u,
    0x54fffbc1u, 0x52800000u, 0xd65f03c0u, 0x4b040060u, 0xd65f03c0u,
};
static const uint32_t kMemchr[] = {
    0xb40003c2u, 0x4e010c21u, 0x927cec09u, 0x3dc00120u, 0xd37ef408u, 0x6e218c00u, 0x0f0c8400u, 0x9e66000au,
    0x9ac8254au, 0xb50001cau, 0xcb000129u, 0x91004129u, 0xeb02013fu, 0x54000222u, 0x3ce96800u, 0x6e218c00u,
    0x0f0c8400u, 0x9e66000au, 0xb4ffff2au, 0xdac0014au, 0xdac0114au, 0x8b4a092au, 0x14000004u, 0xdac0014au,
    0xdac0114au, 0xd342fd4au, 0xeb02015fu, 0x8b0a0000u, 0x9a9f3000u, 0xd65f03c0u, 0xd2800000u, 0xd65f03c0u,
};
static const uint32_t kStrchr[] = {
    0x4e010c22u, 0x927cec08u, 0x3dc00100u, 0x4e209801u, 0x6e228c00u, 0x4ea11c00u, 0x0f0c8400u, 0x9e660009u,
    0xd37ef40au, 0x9aca2529u, 0x9aca2129u, 0xb5000109u, 0x3cc10d00u, 0x4e209801u, 0x6e228c00u, 0x4ea11c00u,
    0x0f0c8400u, 0x9e660009u, 0xb4ffff49u, 0xd100052au, 0x8a29014au, 0xdac0114au, 0x91004108u, 0xcb4a0900u,
    0x39400009u, 0x6b21013fu, 0x9a9f0000u, 0xd65f03c0u,
};
static const uint32_t kUnfairLock[] = {
    0xd53bd068u, 0x5280000au, 0xb9401909u, 0x88ea7c09u, 0x3500004au, 0xd65f03c0u, 0xd4000001u, 0xd65f03c0u,
};
static const uint32_t kUnfairUnlock[] = {
    0xd53bd068u, 0xb9401909u, 0x2a0903eau, 0x88aafc1fu, 0x6b09015fu, 0x54000041u, 0xd65f03c0u, 0xd4000001u,
    0xd65f03c0u,
};

// Perf 18: libpthread's QoS encode/decode (SpringBoard ~280K calls), pure arithmetic as in Darling's libpthread qos.c
// (sources tests/arm64/guestlibc/qos_{encode,decode}.s; GUESTLIB_TEST compares them with the native functions).
static const uint32_t kQosEncode[] = {0x92681c48u, 0x528000c9u, 0x7100841fu, 0x54000220u, 0x528000a9u, 0x7100641fu, 0x540001c0u, 0x52800089u, 0x7100541fu, 0x54000160u, 0x52800069u, 0x7100441fu, 0x54000100u, 0x52800049u, 0x7100241fu, 0x540000a0u, 0x52800029u, 0x7100141fu, 0x54000040u, 0x14000008u, 0x11001d2au, 0x5280002bu, 0x1aca216bu, 0xaa0b0108u, 0x5100042cu, 0x12001d8cu, 0xaa0c0108u, 0xaa0803e0u, 0xd65f03c0u};
static const uint32_t kQosDecode[] = {0x52800009u, 0x5280000au, 0x52a4400eu, 0xea0e001fu, 0x54000161u, 0xf2721c1fu, 0x54000121u, 0xf278141fu, 0x540000e0u, 0x5308540bu, 0x5ac0016bu, 0x5ac0116bu, 0x11000569u, 0x13001c0au, 0x1100054au, 0xb4000062u, 0x92681c0cu, 0xf900004cu, 0xb4000041u, 0xb900002au, 0x71001d3fu, 0x54000082u, 0x100000adu, 0x386969a0u, 0xd65f03c0u, 0x52800000u, 0xd65f03c0u, 0x11090500u, 0x00211915u};

// Perf 18: os_unfair_recursive_lock lock/unlock (SpringBoard ~228K calls), as Darling's libplatform lock.c
// (sources tests/arm64/guestlibc/rec_{lock,unlock}.s); X86SIM_A64_GUEST_LOCKS=0 keeps them native too.
static const uint32_t kRecLock[] = {0xd53bd068u, 0xb9401909u, 0x885ffc0au, 0x3500008au, 0x880b7c09u, 0x35ffffabu, 0xd65f03c0u, 0xd5033f5fu, 0x3200014cu, 0x6b09019fu, 0x540000a1u, 0xb940040du, 0x110005adu, 0xb900040du, 0xd65f03c0u, 0xd4000001u, 0xd65f03c0u};
static const uint32_t kRecUnlock[] = {0xd53bd068u, 0xb9401909u, 0xb940040du, 0x3400010du, 0xb940000au, 0x3200014cu, 0x6b09019fu, 0x54000161u, 0x510005adu, 0xb900040du, 0xd65f03c0u, 0x885f7c0au, 0x6b09015fu, 0x54000081u, 0x880bfc1fu, 0x35ffff8bu, 0xd65f03c0u, 0xd5033f5fu, 0xd4000001u, 0xd65f03c0u};

// Perf 22: calls a SwiftUI navigation in Settings made natively ~10-35K times each: kdebug_trace/kdebug_is_enabled
// (tracing is never on: 0), os_unfair_lock_assert_owner (owned: return), pthread_main_np (guest TSD slot 766 flag)
// (sources tests/arm64/guestlibc/{kdebug_zero,assert_owner,main_np}.s)
static const uint32_t kKdebugZero[] = {0x52800000u, 0xd65f03c0u
};
static const uint32_t kAssertOwner[] = {0xd53bd068u, 0xb9401909u, 0xb940000au, 0x3200014au, 0x6b09015fu, 0x54000041u, 0xd65f03c0u, 0xd4000001u, 0xd65f03c0u
};
static const uint32_t kMainNp[] = {0xd53bd068u, 0xf94bf909u, 0xb4000089u, 0xf100053fu, 0x1a9f17e0u, 0xd65f03c0u, 0xd4000001u, 0xd65f03c0u
};

struct GuestFn { const char *name; const uint32_t *code; size_t n; };
static const GuestFn kFns[] = {
    {"__platform_memmove", kMemmove, sizeof kMemmove / 4}, {"__platform_memcpy", kMemmove, sizeof kMemmove / 4},
    {"__platform_bzero", kBzero, sizeof kBzero / 4},       {"__platform_strcmp", kStrcmp, sizeof kStrcmp / 4},
    {"__platform_memcmp", kMemcmp, sizeof kMemcmp / 4},     {"__platform_strlen", kStrlen, sizeof kStrlen / 4},
    {"__platform_strncmp", kStrncmp, sizeof kStrncmp / 4}, {"__platform_memchr", kMemchr, sizeof kMemchr / 4},
    {"__platform_strchr", kStrchr, sizeof kStrchr / 4},     {"__platform_strnlen", kStrnlen, sizeof kStrnlen / 4},
    {"_os_unfair_lock_lock", kUnfairLock, sizeof kUnfairLock / 4},
    {"_os_unfair_lock_lock_with_options", kUnfairLock, sizeof kUnfairLock / 4},
    {"_os_unfair_lock_unlock", kUnfairUnlock, sizeof kUnfairUnlock / 4},
    {"__pthread_qos_class_encode", kQosEncode, sizeof kQosEncode / 4},
    {"__pthread_qos_class_decode", kQosDecode, sizeof kQosDecode / 4},
    {"_os_unfair_recursive_lock_lock_with_options", kRecLock, sizeof kRecLock / 4},
    {"_os_unfair_recursive_lock_unlock", kRecUnlock, sizeof kRecUnlock / 4},
    {"_kdebug_trace", kKdebugZero, sizeof kKdebugZero / 4},
    {"_kdebug_is_enabled", kKdebugZero, sizeof kKdebugZero / 4},
    {"_os_unfair_lock_assert_owner", kAssertOwner, sizeof kAssertOwner / 4},
    {"_pthread_main_np", kMainNp, sizeof kMainNp / 4},
    {"__platform_memset", kMemset, sizeof kMemset / 4},
};

static const GuestFn *find(const std::string &n) {
    static const bool on = !(getenv("X86SIM_A64_GUEST_LIBC") && atoi(getenv("X86SIM_A64_GUEST_LIBC")) == 0);
    if (!on) return nullptr;
    static const bool locks = !(getenv("X86SIM_A64_GUEST_LOCKS") && atoi(getenv("X86SIM_A64_GUEST_LOCKS")) == 0);
    if (!locks && n.rfind("_os_unfair_", 0) == 0) return nullptr;
    for (const auto &f : kFns) if (n == f.name) return &f;
    return nullptr;
}

bool is_guest_libc_export(const std::string &n) { return find(n) != nullptr; }

// Copies the function to o (<= kGuestFnWords); `svc #0` becomes `svc #slow` (the native function's thunk).
size_t emit_guest_libc(const std::string &n, uint32_t *o, u32 slow) {
    const GuestFn *f = find(n);
    for (size_t i = 0; i < f->n; i++) o[i] = f->code[i] == 0xd4000001u ? 0xd4000001u | slow << 5 : f->code[i];
    return f->n;
}

// X86SIM_A64_GUESTLIB_TEST=1: the string functions against glibc, on strings that start or end 0 to 16 bytes from an unmapped page,
// at every length up to 100. Returns the number of wrong answers.
static int test_strings(const std::function<u64(const char *, u64, u64, u64)> &call) {
    constexpr size_t kPage = 0x4000;
    auto page = [] {
        auto *m = (uint8_t *)mmap(nullptr, 3 * kPage, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        mprotect(m + kPage, kPage, PROT_READ | PROT_WRITE);
        return m + kPage;
    };
    uint8_t *const a = page(), *const b = page();
    std::vector<uint8_t> ref(kPage);
    int bad = 0;
    auto sign = [](int v) { return (u64)(v < 0 ? -1 : v > 0); };
    for (u64 p : {(u64)0, (u64)(a + kPage)})  // length 0: nothing may be read or written
        for (const char *name : {"strnlen", "memchr", "memcmp", "strncmp", "memmove", "bzero"}) {
            const bool two = !strcmp(name, "memcmp") || !strcmp(name, "strncmp") || !strcmp(name, "memmove");
            const u64 r = call(name, p, two ? p : 0, 0);
            if (r != (strcmp(name, "memmove") && strcmp(name, "bzero") ? 0 : p)) bad++, fprintf(stderr, "%s: %#lx for length 0 at %#lx\n", name, (unsigned long)r, (unsigned long)p);
        }
    for (int round = 0; round < 8; round++) for (size_t len = 0; len <= 100; len++) for (size_t gap = 0; gap < 17; gap++) {
        auto check = [&](const char *name, u64 got, u64 want) {
            if (got != want && bad++ < 10) fprintf(stderr, "%s: length %zu, %zu from the page's %s: %#lx, not %#lx\n", name, len, gap, round & 1 ? "end" : "start", (unsigned long)got, (unsigned long)want);
        };
        const size_t gap2 = gap * 5 & 15;
        uint8_t *s = round & 1 ? a + kPage - gap - len - 1 : a + gap, *q = round & 1 ? b + kPage - gap2 - len - 1 : b + gap2;
        for (size_t i = 0; i <= len; i++) s[i] = round & 2 ? 1 + random() % 255 : "\x01\x80\xff\x7f"[random() % 4];
        const uint8_t last = s[len], some = s[random() % (len + 1)];
        check("strnlen", call("strnlen", (u64)s, len + 1, 0), len + 1);  // no NUL up to the limit
        for (int c : {(int)some, some | 0x500, 0, (int)(random() % 256)})
            check("memchr", call("memchr", (u64)s, c, len + 1), (u64)memchr(s, c, len + 1));
        for (u64 n : {(u64)SIZE_MAX, (u64)SIZE_MAX - (u64)s, (u64)1 << 63}) check("memchr", call("memchr", (u64)s, some, n), (u64)memchr(s, some, len + 1));
        s[len] = 0;
        check("strlen", call("strlen", (u64)s, 0, 0), len);
        for (u64 n : {(u64)0, (u64)1, (u64)len / 2, (u64)len, (u64)len + 1, (u64)len + 9, (u64)SIZE_MAX, (u64)SIZE_MAX - (u64)s})
            check("strnlen", call("strnlen", (u64)s, n, 0), std::min<u64>(len, n));
        for (int c : {(int)some, some | 0x500, 0, (int)(random() % 256)}) check("strchr", call("strchr", (u64)s, c, 0), (u64)strchr((char *)s, c));
        for (int k = 0; k < 4; k++) {  // equal, two with another byte, one that ends early
            const size_t at = random() % (len + 1);
            memcpy(q, s, len + 1);
            if (k && at < len) q[at] = k == 3 ? 0 : 1 + random() % 255;
            for (auto [x, y] : {std::pair(s, q), std::pair(q, s)}) {
                check("strcmp", sign((int)call("strcmp", (u64)x, (u64)y, 0)), sign(strcmp((char *)x, (char *)y)));
                for (size_t n : {(size_t)0, at, at + 1, len, len + 1}) {
                    check("memcmp", sign((int)call("memcmp", (u64)x, (u64)y, n)), sign(memcmp(x, y, n)));
                    check("strncmp", sign((int)call("strncmp", (u64)x, (u64)y, n)), sign(strncmp((char *)x, (char *)y, n)));
                }
                check("strncmp", sign((int)call("strncmp", (u64)x, (u64)y, SIZE_MAX)), sign(strcmp((char *)x, (char *)y)));
            }
        }
        s[len] = last;
        // up to 1.2 KB (more than 1 KB is the native function's), overlapping in both directions
        const size_t n = len < 100 ? len : 100 + random() % 1100, off = random() % (n + 2);
        uint8_t *lo = round & 1 ? a + kPage - gap - n - off : a + gap, *hi = lo + off;
        if (random() % 2) std::swap(lo, hi);
        for (size_t i = 0; i < kPage; i++) a[i] = (uint8_t)(i * 7 + i / 251 + round);
        memcpy(ref.data(), a, kPage);
        memmove(&ref[lo - a], &ref[hi - a], n);
        check("memmove", call("memmove", (u64)lo, (u64)hi, n), (u64)lo);
        check("memmove", memcmp(ref.data(), a, kPage), 0);
        memset(&ref[lo - a], 0, n);
        call("bzero", (u64)lo, n, 0);
        check("bzero", memcmp(ref.data(), a, kPage), 0);
    }
    return bad;
}

// X86SIM_A64_SVCBENCH=n: time n calls of strlen through its svc thunk and as guest code, then exit.
// X86SIM_A64_GUESTLIB_TEST=1: compare the string and QoS functions with the native ones, then exit.
void svc_bench(GuestThread &t) {
    const char *e = getenv("X86SIM_A64_SVCBENCH");
    const bool test = getenv("X86SIM_A64_GUESTLIB_TEST") != nullptr;
    if (!e && !test) return;
    // bench(fn, arg, n): call fn(arg) n times
    static const uint32_t kLoop[] = {0xa9be53f3u, 0xa9017bf5u, 0xaa0003f3u, 0xaa0103f4u, 0xaa0203f5u, 0xaa1403e0u,
                                     0xd63f0260u, 0xf10006b5u, 0x54ffffa1u, 0xa9417bf5u, 0xa8c253f3u, 0xd65f03c0u};
    auto *page = (uint32_t *)mmap(nullptr, 0x10000, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memcpy(page, kLoop, sizeof kLoop);
    u64 at[16]{};
    for (size_t k = 0; k < 15; k++) {
        const void *nat = dsym(kFns[k].name + 1);
        at[k] = (u64)(page + kGuestFnWords * (k + 1));
        emit_guest_libc(kFns[k].name, page + kGuestFnWords * (k + 1), nat ? add_thunk(kFns[k].name, h_generic, nat) : 0);
    }
    const u64 at_memset = (u64)(page + kGuestFnWords * 16);
    {
        const void *nat = dsym("_platform_memset");
        emit_guest_libc("__platform_memset", page + kGuestFnWords * 16, nat ? add_thunk("__platform_memset", h_generic, nat) : 0);
    }
    if (e) {
        const u64 n = strtoull(e, nullptr, 0);
        static const char str[] = "com.apple.springboard.preferences";  // 33 bytes
        u64 svc = 0;
        for (u32 i = 0, m = thunk_count(); i < m && !svc; i++) if (g_thunks[i].name == "__platform_strlen") svc = stub_code(i);
        for (u64 fn : {svc, at[5], svc, at[5]}) {
            timespec a, b;
            clock_gettime(CLOCK_MONOTONIC, &a);
            u64 args[3] = {fn, (u64)str, n};
            t.call((u64)page, args, 3);
            clock_gettime(CLOCK_MONOTONIC, &b);
            fprintf(stderr, "svcbench: %s strlen %.1f ns/call\n", fn == svc ? "svc" : "guest",
                    ((b.tv_sec - a.tv_sec) * 1e9 + (b.tv_nsec - a.tv_nsec)) / (double)n);
        }
    }
    if (test) {
        srandom(1);
        int bad = test_strings([&](const char *name, u64 a, u64 b, u64 c) {
            size_t k = 0;
            while (strcmp(kFns[k].name + sizeof "__platform_" - 1, name)) k++;
            return t.call(at[k], (u64[]){a, b, c}, 3).rax;
        });
        for (int it = 0; it < 20000 && bad <= 10; it++) {
            // Perf 18: QoS encode/decode against Darling's native functions
            static auto *nenc = (u64 (*)(u32, int, u64))dsym("_pthread_qos_class_encode");
            static auto *ndec = (u32 (*)(u64, int *, u64 *))dsym("_pthread_qos_class_decode");
            static const u32 qcs[] = {0, 5, 9, 0x11, 0x15, 0x19, 0x21, 7, 0x40};
            const u32 qc = qcs[random() % 9];
            const int rel = (int)(random() % 24) - 20;
            const u64 fl = ((u64)random() << 32) ^ (u64)random();
            if (nenc) {
                const u64 g = t.call(at[13], (u64[]){qc, (u64)(u32)rel, fl}, 3).rax, n = nenc(qc, rel, fl);
                if (g != n) { bad++; fprintf(stderr, "qos_encode mismatch qc %#x rel %d flags %#lx: %#lx vs %#lx\n", qc, rel, (unsigned long)fl, (unsigned long)g, (unsigned long)n); }
            }
            if (ndec) {
                u64 pp = random() % 2 ? (nenc ? nenc(qc, rel, fl) : 0) : (((u64)random() << 32) ^ (u64)random());
                if (random() % 2) pp &= 0xffffffffull;
                int gr = -99, nr = -99; u64 gf = 1, nf = 1;
                const u32 g = (u32)t.call(at[14], (u64[]){pp, (u64)&gr, (u64)&gf}, 3).rax, n = ndec(pp, &nr, &nf);
                if (g != n || gr != nr || gf != nf) { bad++; fprintf(stderr, "qos_decode mismatch pp %#lx: %#x/%d/%#lx vs %#x/%d/%#lx\n", (unsigned long)pp, g, gr, (unsigned long)gf, n, nr, (unsigned long)nf); }
            }
            {  // memset
                static auto *buf = (unsigned char *)malloc(0x1000), *ref = (unsigned char *)malloc(0x1000);
                const size_t a = random() % 64, len = random() % 4 ? random() % 40 : random() % 2000;
                const int v = random() & 0xffff;
                memset(buf, 0x5a, 0x1000), memset(ref, 0x5a, 0x1000), memset(ref + a, v, len);
                const u64 r = t.call(at_memset, (u64[]){(u64)(buf + a), (u64)v, len}, 3).rax;
                if (r != (u64)(buf + a) || memcmp(ref, buf, 0x1000)) { bad++; fprintf(stderr, "memset mismatch %zu %zu\n", a, len); }
            }
        }
        fprintf(stderr, "guestlib test: %d mismatches (qos natives %s)\n", bad,
                dsym("_pthread_qos_class_encode") && dsym("_pthread_qos_class_decode") ? "compared" : "NOT FOUND");
    }
    exit(0);
}

}  // namespace a64
