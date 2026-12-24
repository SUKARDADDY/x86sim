// x86Sim: libarm64jit replaces four functions of dyld_sim with its own arm64 routines (linux/arm64jit/dyldsim.s, guest_strings.h):
// mach_o::GenericTrie::find (export tries, the dyld cache's path trie), strlen, strnlen and memcmp. This compares each
// one, called in the loaded dyld_sim, with Apple's, called in a private mapping of the same file. find: the same answer
// for every name of the loaded images' export tries, near misses of them, and tries with random bytes changed. The
// string functions: every alignment and length up to 80. Each buffer ends at an unmapped page, so a read past its end
// faults. The same for its section lookup (addressInCodeSection). Prints "dyldfuncs: ok"
// and exits 0. With X86SIM_A64_DYLD_ROUTINES=0 it compares Apple's with themselves.
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <mach-o/dyld_images.h>
#include <mach-o/loader.h>
#include <mach/mach.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

typedef struct { const uint8_t *p; uint64_t n; bool ok; } Res;  // returned through x8, as std::optional<std::span>
typedef struct { const uint8_t *p; uint64_t n; } Trie;
typedef Res (*Find)(const Trie *, const char *, uint64_t, bool);

// find's code after its first instruction (which is replaced)
static const uint32_t kSig[] = {0xa90167fau, 0xa9025ff8u, 0xa90357f6u, 0xa9044ff4u, 0xa9057bfdu, 0x910143fdu, 0xaa0803f3u,
                                0xf9400408u, 0xb4000fe8u, 0xaa0303f4u, 0xaa0203f6u, 0xaa0103f7u, 0xaa0003f5u};

static Find apple, ours;
static uint64_t calls, hits;
static uint32_t seed = 1;
static uint32_t rnd(void) { seed ^= seed << 13, seed ^= seed >> 17, seed ^= seed << 5; return seed; }

// whether the walk ends within a bound (a changed child offset can make a cycle of empty edges: find never returns)
static bool ends(Trie t, const char *s, uint64_t n, bool us) {
    uint64_t o = 0;
    for (int nodes = 0; nodes < 4000; nodes++) {
        uint64_t v = 0; int sh = 0;
        for (;; o++) {
            if (o >= t.n) return true;
            v |= (uint64_t)(t.p[o] & 127) << (sh & 63);
            if (!(t.p[o] & 128)) break;
            if (sh > 56) return true;
            sh += 7;
        }
        if (!n && v) return true;
        if (v >= t.n - o) return true;
        o += v + 1;
        if (o >= t.n) return true;
        uint8_t kids = t.p[o++];
        bool down = false;
        for (; kids && !down; kids--) {
            uint64_t k = 0; bool flag = us && !nodes, miss = false;
            if (o < t.n && !t.p[o] && flag) miss = true;
            for (; o < t.n && t.p[o]; o++) {
                if (flag) { flag = false; miss = t.p[o] != '_'; continue; }
                if (!miss && k < n && (uint8_t)s[k] == t.p[o]) k++;
                else miss = true;
            }
            o++;
            uint64_t c = 0; int sh2 = 0;
            for (;; o++) {
                if (o >= t.n) return true;
                c |= (uint64_t)(t.p[o] & 127) << (sh2 & 63);
                if (!(t.p[o] & 128)) break;
                if (sh2 > 56) return true;
                sh2 += 7;
            }
            if (!c || c >= t.n) return true;
            if (miss) o++;
            else s += k, n -= k, o = c, down = true;
        }
        if (!down) return true;
    }
    return false;
}

static void check(Trie t, const char *s, bool us) {
    const uint64_t n = strlen(s);
    if (!ends(t, s, n, us)) return;
    const Res a = apple(&t, s, n, us), b = ours(&t, s, n, us);
    calls++, hits += a.ok;
    if (a.ok != b.ok || (a.ok && (a.p != b.p || a.n != b.n))) {
        printf("dyldfuncs: FAIL: \"%s\" flag %d: dyld %d %td %llu, ours %d %td %llu\n", s, us, a.ok, a.ok ? a.p - t.p : 0, a.ok ? a.n : 0,
               b.ok, b.ok ? b.p - t.p : 0, b.ok ? b.n : 0);
        exit(1);
    }
}

static void variants(Trie t, const char *name) {
    char s[4096];
    check(t, name, false), check(t, name, true);
    if (*name) check(t, name + 1, false), check(t, name + 1, true);
    const size_t n = strlen(name);
    if (n + 2 > sizeof s) return;
    memcpy(s, name, n + 1);
    s[n] = "aZ_0"[rnd() & 3], s[n + 1] = 0, check(t, s, false);
    if (!n) return;
    s[n] = 0, s[n - 1 - rnd() % n] ^= 1 + rnd() % 6, check(t, s, rnd() & 1);
    memcpy(s, name, n + 1), s[rnd() % n] = 0, check(t, s, rnd() & 1);
}

static uint64_t left;  // names still wanted of this trie
static void names(Trie t, uint64_t o, char *s, size_t len, void (*fn)(Trie, const char *), Trie q) {
    if (o >= t.n || !left) return;
    uint64_t v = 0; int sh = 0;
    do v |= (uint64_t)(t.p[o] & 127) << sh, sh += 7; while (t.p[o++] & 128);
    if (v) { s[len] = 0, left--; fn(q, s); }
    o += v;
    for (uint8_t kids = t.p[o++]; kids && left; kids--) {
        size_t l = len;
        while (t.p[o] && l < 4000) s[l++] = (char)t.p[o++];
        o++;
        uint64_t c = 0; sh = 0;
        do c |= (uint64_t)(t.p[o] & 127) << sh, sh += 7; while (t.p[o++] & 128);
        names(t, c, s, l, fn, q);
    }
}

static const void *locate(const uint8_t *base, size_t size, const uint32_t *sig, size_t bytes) {
    for (size_t i = 0; i + bytes + 4 <= size; i += 4)
        if (!memcmp(base + i + 4, sig, bytes)) return base + i;
    return NULL;
}

static const uint32_t kStrlen[] = {0xf2400809u, 0x540001c0u, 0x39400008u, 0x340004a8u, 0xcb090008u, 0x91002108u};
static const uint32_t kStrnlen[] = {0xaa0003e8u, 0xd2800000u, 0x38606909u, 0x340000a9u, 0x91000400u, 0xeb00003fu};
static const uint32_t kMemcmp[] = {0x38401408u, 0x38401429u, 0x6b090108u, 0x54000081u, 0xf1000442u, 0x54ffff61u};

static int strings(const uint8_t *file, const uint8_t *loaded, size_t text, size_t pg) {
    size_t (*len[2])(const char *) = {locate(file, text, kStrlen, sizeof kStrlen), locate(loaded, text, kStrlen, sizeof kStrlen)};
    size_t (*nlen[2])(const char *, size_t) = {locate(file, text, kStrnlen, sizeof kStrnlen), locate(loaded, text, kStrnlen, sizeof kStrnlen)};
    int (*cmp[2])(const void *, const void *, size_t) = {locate(file, text, kMemcmp, sizeof kMemcmp), locate(loaded, text, kMemcmp, sizeof kMemcmp)};
    if (!len[0] || !len[1] || !nlen[0] || !nlen[1] || !cmp[0] || !cmp[1]) return puts("dyldfuncs: strings skipped: another dyld_sim build"), 0;
    printf("dyldfuncs: strlen %s, strnlen %s, memcmp %s\n", *(uint32_t *)len[0] == *(uint32_t *)len[1] ? "not replaced" : "replaced",
           *(uint32_t *)nlen[0] == *(uint32_t *)nlen[1] ? "not replaced" : "replaced", *(uint32_t *)cmp[0] == *(uint32_t *)cmp[1] ? "not replaced" : "replaced");
    uint8_t *m[2];
    for (int i = 0; i < 2; i++) {
        m[i] = mmap(NULL, 2 * pg, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        mprotect(m[i] + pg, pg, PROT_NONE);
    }
    uint64_t n = 0;
    for (int round = 0; round < 12; round++) {
        for (size_t i = 0; i < 2 * 400; i++) m[i / 400][pg - 1 - i % 400] = round & 1 ? 1 + rnd() % 255 : "\x01\x80\xff\x7f"[rnd() & 3];
        for (size_t l = 0; l <= 80; l++)
            for (size_t gap = 0; gap < 17; gap++) {  // gap 0: the last byte is the page's last
                uint8_t *s = m[0] + pg - gap - l - 1, *q = m[1] + pg - (gap * 5 & 15) - l;
                const uint8_t keep = s[l];
                s[l] = 0;
                const size_t lim[] = {0, 1, l / 2, l, l + 1, l + 9, l + gap + 1, SIZE_MAX, SIZE_MAX - (size_t)s};
                if (len[0]((char *)s) != len[1]((char *)s)) return printf("dyldfuncs: FAIL: strlen %zu gap %zu\n", l, gap), 1;
                for (int k = 0; k < 9; k++, n++)
                    if (nlen[0]((char *)s, lim[k]) != nlen[1]((char *)s, lim[k])) return printf("dyldfuncs: FAIL: strnlen %zu of %zu gap %zu\n", l, lim[k], gap), 1;
                s[l] = keep;
                memcpy(q, s, l);
                for (int k = 0; k < 4; k++, n++) {
                    const size_t at = l ? rnd() % l : 0;
                    const uint8_t was = l ? q[at] : 0;
                    if (k && l) q[at] = (uint8_t)rnd();
                    const int a = cmp[0](s, q, l), b = cmp[1](s, q, l);
                    if (l) q[at] = was;
                    if (a != b) return printf("dyldfuncs: FAIL: memcmp %zu gap %zu: %d, ours %d\n", l, gap, a, b), 1;
                }
                // no NUL before the limit, which ends at the unmapped page
                if (nlen[0]((char *)s + gap % 8, l + gap + 1 - gap % 8) != nlen[1]((char *)s + gap % 8, l + gap + 1 - gap % 8))
                    return printf("dyldfuncs: FAIL: strnlen unterminated %zu gap %zu\n", l, gap), 1;
            }
    }
    printf("dyldfuncs: %llu string calls\n", n);
    return 0;
}

// mach_o::Header::addressInCodeSection, found by the block that follows it: every loaded image's load commands, at the edges of each section,
// then with bytes changed; they end at an unmapped page. Not under 28 bytes: dyld stops with a trap there
static int code_sections(const uint8_t *file, const uint8_t *loaded, size_t text, size_t pg) {
    static const uint32_t block[] = {0xf9401c28u, 0xf9401409u, 0xeb09011fu, 0x540001e8u, 0xf940202au, 0x8b080148u, 0xeb08013fu, 0x54000162u, 0xb9402c28u};
    typedef struct { const void *mh; uint64_t size; } Header;
    bool (*in[2])(const Header *, uint64_t) = {locate(file + 33 * 4, text - 33 * 4, block, sizeof block), locate(loaded + 33 * 4, text - 33 * 4, block, sizeof block)};
    if (!in[0] || !in[1]) return puts("dyldfuncs: code sections skipped: another dyld_sim build"), 0;
    for (int k = 0; k < 2; k++) in[k] = (void *)((uint32_t *)in[k] - 33);
    printf("dyldfuncs: code sections %s\n", *(uint32_t *)in[0] == *(uint32_t *)in[1] ? "not replaced" : "replaced");
    uint8_t *m = mmap(NULL, 5 * pg, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    mprotect(m + 4 * pg, pg, PROT_NONE);
    uint64_t n = 0, yes = 0;
    for (uint32_t i = 0; i < _dyld_image_count(); i++) {
        const struct mach_header_64 *mh = (const void *)_dyld_get_image_header(i);
        const size_t size = sizeof *mh + mh->sizeofcmds;
        if (size > 4 * pg) continue;
        static uint64_t edges[4096];
        size_t e = 0;
        const struct load_command *lc = (const void *)(mh + 1);
        for (uint32_t k = 0; k < mh->ncmds; k++, lc = (const void *)((const char *)lc + lc->cmdsize)) {
            const struct section_64 *s = (const void *)((const struct segment_command_64 *)lc + 1);
            if (lc->cmd == LC_SEGMENT_64)
                for (uint32_t j = 0; j < ((const struct segment_command_64 *)lc)->nsects && e < 4090; j++, s++)
                    edges[e++] = s->addr - 1, edges[e++] = s->addr, edges[e++] = s->addr + s->size - 1, edges[e++] = s->addr + s->size;
        }
        edges[e++] = 0, edges[e++] = ~0ull;
        uint8_t *h = m + 4 * pg - size;
        for (uint32_t round = 0; round < 400; round++) {
            Header hd = {h, size};
            memcpy(h, mh, size);
            if (round) {
                // small numbers and single bits in the words the walk reads: the counts and sizes, more often than anywhere
                const uint32_t w = rnd() % 4 ? 4 : 1;
                for (uint32_t c = 1 + rnd() % 2; c; c--) *(uint32_t *)(h + rnd() % (size / 4) * 4) ^= w == 4 ? 1u << (rnd() & 31) : rnd() % 256;
                if (!(rnd() % 4)) ((struct mach_header_64 *)h)->ncmds = rnd() % 64;
                if (!(rnd() % 4)) *(uint32_t *)(h + sizeof *mh + 4) = rnd() % 0x200;
                if (!(rnd() % 4)) hd.size = 28 + rnd() % (size - 27), hd.mh = memmove(m + 4 * pg - hd.size, h, hd.size);
            }
            for (size_t k = round ? rnd() % 16 : 0; k < e; k += round ? 1 + rnd() % 32 : 1, n++) {
                const bool a = in[0](&hd, edges[k]), b = in[1](&hd, edges[k]);
                yes += a;
                if (a != b) return printf("dyldfuncs: FAIL: code section of %#llx, image %u round %u: %d, ours %d\n", edges[k], i, round, a, b), 1;
            }
        }
    }
    printf("dyldfuncs: %llu code section lookups, %llu in one\n", n, yes);
    return 0;
}

int main(int argc, char **argv) {
    const uint64_t per_image = argc > 1 ? strtoull(argv[1], 0, 0) : 60, mutations = argc > 2 ? strtoull(argv[2], 0, 0) : 40;
    struct task_dyld_info di;
    mach_msg_type_number_t cnt = TASK_DYLD_INFO_COUNT;
    if (task_info(mach_task_self(), TASK_DYLD_INFO, (task_info_t)&di, &cnt)) return puts("dyldfuncs: task_info failed"), 1;
    const uint8_t *loaded = (const uint8_t *)((struct dyld_all_image_infos *)di.all_image_info_addr)->dyldImageLoadAddress;
    char path[1024];
    snprintf(path, sizeof path, "%s/usr/lib/dyld_sim", getenv("SIMULATOR_ROOT") ? getenv("SIMULATOR_ROOT") : "");
    const int fd = open(path, O_RDONLY);
    struct stat st;
    if (fd < 0 || fstat(fd, &st)) return printf("dyldfuncs: cannot open %s\n", path), 1;
    const size_t text = 0x5c000;
    uint8_t *file = mmap(NULL, text, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (pread(fd, file, text, 0) != (ssize_t)text || mprotect(file, text, PROT_READ | PROT_EXEC)) return puts("dyldfuncs: cannot map dyld_sim"), 1;
    const size_t pg = (size_t)getpagesize();
    if (strings(file, loaded, text, pg) || code_sections(file, loaded, text, pg)) return 1;
    apple = (Find)locate(file, text, kSig, sizeof kSig), ours = (Find)locate(loaded, text, kSig, sizeof kSig);
    if (!apple || !ours) return puts("dyldfuncs: skipped: another dyld_sim build"), 0;
    printf("dyldfuncs: find at +%#lx, %s\n", (long)((uint8_t *)apple - file), *(uint32_t *)apple == *(uint32_t *)ours ? "not replaced" : "replaced");
    // a terminal size of ~0: "" gets the rest of the trie, and past it the sum would wrap to the bytes after the size
    static const uint8_t wrap[] = {0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 'a', 0, 13, 1, 0, 0};
    for (size_t n = 1; n <= sizeof wrap; n++) check((Trie){wrap, n}, "", false), check((Trie){wrap, n}, "a", false);
    static char s[8192];
    uint32_t images = 0;
    for (uint32_t i = 0; i < _dyld_image_count(); i++) {
        const struct mach_header_64 *mh = (const void *)_dyld_get_image_header(i);
        const struct load_command *lc = (const void *)(mh + 1);
        uint64_t off = 0, size = 0, le = 0, tx = 0;
        for (uint32_t k = 0; k < mh->ncmds; k++, lc = (const void *)((const char *)lc + lc->cmdsize)) {
            if (lc->cmd == LC_SEGMENT_64) {
                const struct segment_command_64 *sg = (const void *)lc;
                if (!strcmp(sg->segname, "__TEXT")) tx = sg->vmaddr;
                if (!strcmp(sg->segname, "__LINKEDIT")) le = sg->vmaddr - sg->fileoff;
            }
            if (lc->cmd == LC_DYLD_EXPORTS_TRIE) off = ((const struct linkedit_data_command *)lc)->dataoff, size = ((const struct linkedit_data_command *)lc)->datasize;
            if (lc->cmd == LC_DYLD_INFO_ONLY) off = ((const struct dyld_info_command *)lc)->export_off, size = ((const struct dyld_info_command *)lc)->export_size;
        }
        if (!size || !le || size > (8u << 20)) continue;
        images++;
        const uint8_t *src = (const uint8_t *)mh - tx + le + off;
        const size_t room = (size + pg - 1) / pg * pg;
        uint8_t *m = mmap(NULL, room + pg, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        mprotect(m + room, pg, PROT_NONE);
        Trie t = {m + room - size, size}, orig = {src, size};
        memcpy((void *)t.p, src, size);
        left = per_image, names(orig, 0, s, 0, variants, t);
        check(t, "", false), check(t, "", true);
        // an empty first edge: with the flag it does not match
        ((uint8_t *)t.p)[2] = 0;
        left = 20, names(orig, 0, s, 0, variants, t);
        ((uint8_t *)t.p)[2] = src[2];
        for (uint64_t k = 0; k < mutations; k++) {
            uint8_t *w = (uint8_t *)t.p;
            const size_t span = size < 600 ? size : 600;  // the nodes every lookup passes
            const uint32_t a = rnd() % span, b = rnd() % size;
            w[a] = rnd() & 1 ? (uint8_t)rnd() : w[a] ^ (1u << (rnd() & 7)), w[b] = (uint8_t)rnd();
            const Trie cut = {t.p, rnd() & 3 ? size : 1 + rnd() % size};
            left = 6, names(orig, 0, s, 0, variants, cut);
            w[a] = src[a], w[b] = src[b];
        }
        munmap(m, room + pg);
    }
    printf("dyldfuncs: %u images, %llu lookups, %llu found\ndyldfuncs: ok\n", images, calls, hits);
    return 0;
}
