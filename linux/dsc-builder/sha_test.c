// x86sim: known answers for linux/dsc-builder's CommonCrypto / corecrypto shims over RFC 6234's code (third_party/rfc6234),
// built and run by build/dsc-builder.sh before the builders. FIPS 180-4's examples (empty, "abc", the two-block messages,
// a million 'a' fed 1000 bytes at a time), 'a' * n around the block and padding edges (n = 55, 56, 63, 64, 65, 111, 112, 119, 120, 127, 128, 129, 1000; answers from
// Python's hashlib), and RFC 4231's HMAC-SHA256 cases 1, 2 and 6 plus a 1-byte key (dyld's CCHmac).
#include <stdio.h>
#include <string.h>
#include <CommonCrypto/CommonDigest.h>
#include <CommonCrypto/CommonDigestSPI.h>
#include <CommonCrypto/CommonHMAC.h>
#include <corecrypto/ccsha1.h>
#include <corecrypto/ccsha2.h>

static int fails;
static void check(const char *what, const unsigned char *got, const char *hex, size_t n) {
    char s[129];
    for (size_t i = 0; i < n; i++) sprintf(s + 2 * i, "%02x", got[i]);
    if (strcmp(s, hex)) { fprintf(stderr, "sha_test: %s: %s, expected %s\n", what, s, hex); fails++; }
}
// one message through every path: CCDigest (CC_SHA<n> one-shot), CC_SHA<n>_Update a byte at a time, ccdigest
static void digests(const char *what, const unsigned char *m, size_t n, const char *h1, const char *h256, const char *h384) {
    unsigned char d[48];
    struct { CCDigestAlgorithm alg; const struct ccdigest_info *di; const char *hex; size_t len; } a[] = {
        { kCCDigestSHA1, ccsha1_di(), h1, 20 }, { kCCDigestSHA256, ccsha256_di(), h256, 32 }, { kCCDigestSHA384, ccsha384_di(), h384, 48 } };
    for (int k = 0; k < 3; k++) {
        CCDigest(a[k].alg, m, n, d); check(what, d, a[k].hex, a[k].len);
        ccdigest(a[k].di, n, m, d); check(what, d, a[k].hex, a[k].len);
    }
    CC_SHA1_CTX c1; CC_SHA1_Init(&c1); for (size_t i = 0; i < n; i++) CC_SHA1_Update(&c1, m + i, 1); CC_SHA1_Final(d, &c1); check(what, d, h1, 20);
    CC_SHA256_CTX c2; CC_SHA256_Init(&c2); for (size_t i = 0; i < n; i++) CC_SHA256_Update(&c2, m + i, 1); CC_SHA256_Final(d, &c2); check(what, d, h256, 32);
    CC_SHA384_CTX c3; CC_SHA384_Init(&c3); for (size_t i = 0; i < n; i++) CC_SHA384_Update(&c3, m + i, 1); CC_SHA384_Final(d, &c3); check(what, d, h384, 48);
}

int main(void) {
    static unsigned char as[1000];
    memset(as, 'a', sizeof as);
    digests("empty", (const unsigned char *)"", 0,
        "da39a3ee5e6b4b0d3255bfef95601890afd80709",
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b");
    digests("abc", (const unsigned char *)"abc", 3,
        "a9993e364706816aba3e25717850c26c9cd0d89d",
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7");
    digests("FIPS 180 two-block (448 bits)", (const unsigned char *)"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq", 56,
        "84983e441c3bd26ebaae4aa1f95129e5e54670f1",
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        "3391fdddfc8dc7393707a65b1b4709397cf8b1d162af05abfe8f450de5f36bc6b0455a8520bc4e6f5fe95b1fe3c8452b");
    digests("FIPS 180 SHA-384 two-block (896 bits)", (const unsigned char *)"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu", 112,
        "a49b2446a02c645bf419f995b67091253a04a259",
        "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
        "09330c33f71147e83d192fc782cd1b4753111b173b3b05d22fa08086e3b0f712fcc7c71a557e2db966c3e9fa91746039");
    digests("'a' * 55", as, 55, "c1c8bbdc22796e28c0e15163d20899b65621d65a",
        "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
        "5d91ac7e74e62b5c728904b40f10784d66b7af9cb6302123e48c92f0432ceb8d2a92c02de77dcb29ed75c4b42bde46f4");
    digests("'a' * 56", as, 56, "c2db330f6083854c99d4b5bfb6e8f29f201be699",
        "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
        "8a8d9649ea04e993a6ca7135af7e3392cc5fca84f8531cac7aa3feed4eb98f55dcbe0f3284b61c6f35f98b02cc644b4c");
    digests("'a' * 63", as, 63, "03f09f5b158a7a8cdad920bddc29b81c18a551f5",
        "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34",
        "7e7f097e95b52bb8f53383450ecaf9868187c130981730c03b6d573adfc0b991e365244e5b4bfa082bfb43c517d37120");
    digests("'a' * 64", as, 64, "0098ba824b5c16427bd7a1122a5a442a25ec644d",
        "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
        "2e404b9339da795776e510d96930b3be2904c500395b8cb7413334b82d4dec413b4b8113045a05bbbcff846f027423f6");
    digests("'a' * 65", as, 65, "11655326c708d70319be2610e8a57d9a5b959d3b",
        "635361c48bb9eab14198e76ea8ab7f1a41685d6ad62aa9146d301d4f17eb0ae0",
        "a2b797de45aa1d20594e2ea0cb1801d6dd7ffa3a58281c37dde04029f1c98157bb6eb005e90dd76b79a1d6ddd52dd58d");
    digests("'a' * 111", as, 111, "ac877859d427d9192054eea8feb3b8a403ef83a5",
        "6374f73208854473827f6f6a3f43b1f53eaa3b82c21c1a6d69a2110b2a79baad",
        "3c37955051cb5c3026f94d551d5b5e2ac38d572ae4e07172085fed81f8466b8f90dc23a8ffcdea0b8d8e58e8fdacc80a");
    digests("'a' * 112", as, 112, "689993727ba37386bb032495e9dbdfb4dd1ba744",
        "f54353008a2553262ecdc4a34749563ba0950e8b0fc8652780b0a614b99683c1",
        "187d4e07cb306103c69967bf544d0dfbe9042577599c73c330abc0cb64c61236d5ed565ee19119d8c31779a38f791fcd");
    digests("'a' * 119", as, 119, "ee971065aaa017e0632a8ca6c77bb3bf8b1dfc56",
        "31eba51c313a5c08226adf18d4a359cfdfd8d2e816b13f4af952f7ea6584dcfb",
        "c2fbb1911d6889e3db556b482236ab82f3c736f00a22c088641a09fdbbca27e3f1e3b6235bad20aee1ca083c76ac590c");
    digests("'a' * 120", as, 120, "f34c1488385346a55709ba056ddd08280dd4c6d6",
        "2f3d335432c70b580af0e8e1b3674a7c020d683aa5f73aaaedfdc55af904c21c",
        "ca2f7755efa04d43651f9bcb466044511102e472c2a3981c836b487ee4508ca8461f8c396653123400762de4d6d17e63");
    digests("'a' * 127", as, 127, "89d95fa32ed44a7c610b7ee38517ddf57e0bb975",
        "c57e9278af78fa3cab38667bef4ce29d783787a2f731d4e12200270f0c32320a",
        "9bd06b1763c2cf7aef40e795dc65bc96d59c41b537f3ad72ebdefd485476b5717c1aeb37c327fe9c1831b12b9efd08ae");
    digests("'a' * 128", as, 128, "ad5b3fdbcb526778c2839d2f151ea753995e26a0",
        "6836cf13bac400e9105071cd6af47084dfacad4e5e302c94bfed24e013afb73e",
        "edb12730a366098b3b2beac75a3bef1b0969b15c48e2163c23d96994f8d1bef760c7e27f3c464d3829f56c0d53808b0b");
    digests("'a' * 129", as, 129, "d96debf1bdcbc896e6c134ea76e8141f40d78536",
        "c12cb024a2e5551cca0e08fce8f1c5e314555cc3fef6329ee994a3db752166ae",
        "39b6f5a7b0e781dbc419f72e49b30eaac10f2c98c4403bc610da31067fd1b48f324138c8615d2b496d08d73d5e865326");
    digests("'a' * 1000", as, 1000, "291e9a6c66994949b57ba5e650361e98fc36b1ba",
        "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3",
        "f54480689c6b0b11d0303285d9a81b21a93bca6ba5a1b4472765dca4da45ee328082d469c650cd3b61b16d3266ab8ced");
    // a million 'a', 1000 bytes at a time
    unsigned char d[48];
    const struct ccdigest_info *dis[3] = { ccsha1_di(), ccsha256_di(), ccsha384_di() };
    const char *million[3] = { "34aa973cd4c4daa4f61eeb2bdbad27316534016f",
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
        "9d0e1809716474cb086e834e310a4a1ced149e9c00f248527972cec5704c2a5b07b8b3dc38ecc4ebae97ddd87f3d8985" };
    for (int k = 0; k < 3; k++) {
        ccdigest_di_decl(dis[k], c);
        ccdigest_init(dis[k], c);
        for (int i = 0; i < 1000; i++) ccdigest_update(dis[k], c, sizeof as, as);
        ccdigest_final(dis[k], c, d);
        check("a million 'a'", d, million[k], dis[k]->output_size);
    }
    // HMAC-SHA256
    unsigned char k1[20], k6[131], abc300[300];
    memset(k1, 0x0b, sizeof k1);
    memset(k6, 0xaa, sizeof k6);
    for (int i = 0; i < 300; i++) abc300[i] = "abc"[i % 3];
    CCHmac(kCCHmacAlgSHA256, k1, 20, "Hi There", 8, d);
    check("RFC 4231 case 1", d, "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7", 32);
    CCHmac(kCCHmacAlgSHA256, "Jefe", 4, "what do ya want for nothing?", 28, d);
    check("RFC 4231 case 2", d, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843", 32);
    CCHmac(kCCHmacAlgSHA256, k6, 131, "Test Using Larger Than Block-Size Key - Hash Key First", 54, d);
    check("RFC 4231 case 6", d, "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54", 32);
    CCHmac(kCCHmacAlgSHA256, "\x01", 1, abc300, 300, d);
    check("1-byte key", d, "524b6e76a9bdbc0c8cf28075a8c629fd9352c47636e519a2d1db5adb6704568b", 32);
    if (fails) return 1;
    printf("sha_test: SHA-1/256/384 and HMAC-SHA256 known answers ok\n");
    return 0;
}
