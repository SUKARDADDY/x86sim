#pragma once
// x86sim: CommonCrypto's digests for the dyld cache builder, over RFC 6234's reference SHA code
// (linux/dsc-builder/third_party/rfc6234; ../../sha_test.c checks them)
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
#include "sha.h"
#ifdef __cplusplus
}
#endif

#define CC_MD5_DIGEST_LENGTH    16
#define CC_SHA1_DIGEST_LENGTH   20
#define CC_SHA256_DIGEST_LENGTH 32
#define CC_SHA384_DIGEST_LENGTH 48
#define CC_SHA512_DIGEST_LENGTH 64
typedef uint32_t CC_LONG;
typedef SHA1Context CC_SHA1_CTX;
typedef SHA256Context CC_SHA256_CTX;
typedef SHA384Context CC_SHA384_CTX;

// CC_SHA<n>_Init / _Update / _Final (1 on success) and the one-shot CC_SHA<n>
#define X86SIM_CC_SHA(n) \
static inline int CC_SHA##n##_Init(CC_SHA##n##_CTX *c) { return SHA##n##Reset(c) == shaSuccess; } \
static inline int CC_SHA##n##_Update(CC_SHA##n##_CTX *c, const void *d, CC_LONG len) { \
    return SHA##n##Input(c, (const uint8_t *)d, len) == shaSuccess; \
} \
static inline int CC_SHA##n##_Final(unsigned char *md, CC_SHA##n##_CTX *c) { return SHA##n##Result(c, md) == shaSuccess; } \
static inline unsigned char *CC_SHA##n(const void *d, CC_LONG len, unsigned char *md) { \
    CC_SHA##n##_CTX c; CC_SHA##n##_Init(&c); CC_SHA##n##_Update(&c, d, len); CC_SHA##n##_Final(md, &c); return md; \
}
X86SIM_CC_SHA(1)
X86SIM_CC_SHA(256)
X86SIM_CC_SHA(384)
#undef X86SIM_CC_SHA
