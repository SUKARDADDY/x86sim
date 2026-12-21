# RFC 6234 reference code

SHA-1, SHA-224/256, SHA-384/512, USHA and HMAC from [RFC 6234](https://www.rfc-editor.org/rfc/rfc6234) section 8
("US Secure Hash Algorithms (SHA and SHA-based HMAC and HKDF)", D. Eastlake 3rd and T. Hansen, May 2011), the IETF's
reference implementation. The files are the RFC's code as published (rfc6234.txt, sha256
8f39f02a57bfd1da15634706724a585766e6223f77ecdaf243cad16cd3a1aa1b of the text), with the page breaks removed; nothing
else is changed. Licence: LICENSE (BSD-3-Clause, IETF Trust).

x86sim-dsc-builder (build/dsc-builder.sh) uses them under the CommonCrypto / corecrypto shims in ../../shim-inc;
../../sha_test.c checks the shims against FIPS 180-4 and RFC 4231 known answers at every build.
