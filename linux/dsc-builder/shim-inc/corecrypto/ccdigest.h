#pragma once
// x86sim: corecrypto's digest interface for the dyld cache builder, over RFC 6234's USHA (any SHA by its version)
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <limits.h>
#include <CommonCrypto/CommonDigest.h>
struct ccdigest_info {
    size_t output_size;
    size_t state_size;
    size_t block_size;
    SHAversion alg;
};
typedef USHAContext ccdigest_ctx_t_impl;
#define ccdigest_di_decl(di, name) ccdigest_ctx_t_impl name##_storage; ccdigest_ctx_t_impl *name = &name##_storage
static inline void ccdigest_init(const struct ccdigest_info *di, ccdigest_ctx_t_impl *ctx) {
    USHAReset(ctx, di->alg);
}
static inline void ccdigest_update(const struct ccdigest_info *di, ccdigest_ctx_t_impl *ctx, size_t len, const void *data) {
    (void)di;
    const uint8_t *p = (const uint8_t *)data;
    for (; len > UINT_MAX; len -= UINT_MAX, p += UINT_MAX) USHAInput(ctx, p, UINT_MAX);   // USHAInput takes an unsigned
    USHAInput(ctx, p, (unsigned)len);
}
static inline void ccdigest_final(const struct ccdigest_info *di, ccdigest_ctx_t_impl *ctx, unsigned char *digest) {
    (void)di;
    USHAResult(ctx, digest);
}
static inline void ccdigest_di_clear(const struct ccdigest_info *di, ccdigest_ctx_t_impl *ctx) {
    (void)di;
    memset(ctx, 0, sizeof(*ctx));
}
static inline void ccdigest(const struct ccdigest_info *di, size_t len, const void *data, unsigned char *digest) {
    ccdigest_di_decl(di, c);
    ccdigest_init(di, c);
    ccdigest_update(di, c, len, data);
    ccdigest_final(di, c, digest);
    ccdigest_di_clear(di, c);
}
