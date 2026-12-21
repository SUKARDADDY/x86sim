#pragma once
#include <corecrypto/ccdigest.h>
#define CCSHA256_OUTPUT_SIZE 32
#define CCSHA384_OUTPUT_SIZE 48
#define CCSHA512_OUTPUT_SIZE 64
static inline const struct ccdigest_info *ccsha256_di(void) {
    static const struct ccdigest_info info = { 32, 32, 64, SHA256 };
    return &info;
}
static inline const struct ccdigest_info *ccsha384_di(void) {
    static const struct ccdigest_info info = { 48, 64, 128, SHA384 };
    return &info;
}
