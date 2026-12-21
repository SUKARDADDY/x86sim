#pragma once
// x86sim: CommonCrypto's HMAC for the dyld cache builder, over RFC 6234's reference HMAC code (third_party/rfc6234)
#include <limits.h>
#include <CommonCrypto/CommonDigest.h>
#include <corecrypto/ccsha1.h>
#include <corecrypto/ccsha2.h>
typedef uint32_t CCHmacAlgorithm;
enum { kCCHmacAlgSHA1 = 0, kCCHmacAlgMD5 = 1, kCCHmacAlgSHA256 = 2, kCCHmacAlgSHA384 = 3, kCCHmacAlgSHA512 = 4 };
static inline void CCHmac(CCHmacAlgorithm alg, const void *key, size_t keyLen, const void *data, size_t dataLen, void *macOut) {
    HMACContext c;
    hmacReset(&c, alg == kCCHmacAlgSHA256 ? SHA256 : alg == kCCHmacAlgSHA384 ? SHA384 : alg == kCCHmacAlgSHA512 ? SHA512 : SHA1,
              (const unsigned char *)key, (int)keyLen);
    const unsigned char *p = (const unsigned char *)data;
    for (; dataLen > INT_MAX; dataLen -= INT_MAX, p += INT_MAX) hmacInput(&c, p, INT_MAX);   // hmacInput takes an int
    hmacInput(&c, p, (int)dataLen);
    hmacResult(&c, (uint8_t *)macOut);
}
