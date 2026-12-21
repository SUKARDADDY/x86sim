#pragma once
#include <corecrypto/ccdigest.h>
#define CCSHA1_OUTPUT_SIZE 20
static inline const struct ccdigest_info *ccsha1_di(void) {
    static const struct ccdigest_info info = { 20, 20, 64, SHA1 };
    return &info;
}
