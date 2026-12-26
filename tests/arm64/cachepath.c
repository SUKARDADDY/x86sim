// x86Sim: what dyld says about the process's shared cache: its file path, UUID and address range. CloudKit's cloudd makes an
// NSString of the path at start; a NULL path ended it with an exception every time on iOS 26.5. Prints the three and
// "cachepath: ok" (exit 0) when the path names a readable file whose header has the same UUID and the range holds
// libobjc; else "cachepath: FAIL" and exit 1.
// Build: xcrun -sdk iphonesimulator clang -target arm64-apple-ios17.0-simulator -O1 -o cachepath.sim cachepath.c
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <uuid/uuid.h>

extern const char *dyld_shared_cache_file_path(void);
extern bool _dyld_get_shared_cache_uuid(uuid_t uuid);
extern const void *_dyld_get_shared_cache_range(size_t *length);

int main(void) {
    const char *path = dyld_shared_cache_file_path();
    uuid_t u = {0};
    const bool have = _dyld_get_shared_cache_uuid(u);
    uuid_string_t us;
    uuid_unparse(u, us);
    size_t len = 0;
    const uint8_t *base = _dyld_get_shared_cache_range(&len);
    printf("path %s\nuuid %s%s\nrange %p + %#zx\n", path ? path : "(null)", us, have ? "" : " (none)", base, len);
    bool ok = path && have && base && len;
    if (path) {
        uint8_t h[0x68] = {0};
        const int fd = open(path, O_RDONLY);
        const bool same = fd >= 0 && pread(fd, h, sizeof h, 0) == (ssize_t)sizeof h && memcmp(h + 0x58, u, 16) == 0;  // dyld_cache_header.uuid
        if (!same) printf("the file at the path %s\n", fd < 0 ? "does not open" : "has another UUID");
        ok = ok && same;
        if (fd >= 0) close(fd);
    }
    const uint8_t *f = NULL;  // libobjc's header: in the cache
    for (uint32_t i = 0; i < _dyld_image_count() && !f; i++) {
        const char *n = _dyld_get_image_name(i);
        const size_t l = strlen(n);
        if (l >= 16 && !strcmp(n + l - 16, "/libobjc.A.dylib")) f = (const uint8_t *)_dyld_get_image_header(i);
    }
    if (!(f >= base && f < base + len)) printf("the range does not hold libobjc at %p\n", (const void *)f);
    ok = ok && f >= base && f < base + len;
    printf("cachepath: %s\n", ok ? "ok" : "FAIL");
    return ok ? 0 : 1;
}
