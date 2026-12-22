// GitHub issue #730: file system compressed files (decmpfs), written as AppleArchive's extractor writes them: the
// compressed data in the "com.apple.decmpfs" attribute or the resource fork, an empty data fork, then UF_COMPRESSED.
// Each must read back its data (APFS decompresses it; here libsimshim's simshim_decmpfs.c). Types 3 (zlib), 7 / 8
// (LZVN), 11 / 12 (LZFSE), 13 / 14 (LZBITMAP); the resource fork ones with a chunk kept uncompressed. And UF_COMPRESSED
// on a plain file: no error, the flag not kept, the data as written.
// Usage: decmpfs DIR (a writable directory). Prints one line per case and "decmpfs: N failed".
#include <compression.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/xattr.h>
#include <unistd.h>

enum { CHUNK = 65536 };

// type's data compressed into out (marker + data if that is not smaller); returns its size
static size_t pack(unsigned char* out, size_t cap, const unsigned char* in, size_t n, uint32_t type)
{
	uint32_t a = type <= 3 ? COMPRESSION_ZLIB : type <= 8 ? 0x900 /* LZVN */ : type <= 12 ? COMPRESSION_LZFSE : COMPRESSION_LZBITMAP;
	size_t k = 0;
	if (type <= 3) {  // a zlib stream: header, raw deflate, Adler-32
		out[0] = 0x78, out[1] = 0x5e;
		k = compression_encode_buffer(out + 2, cap - 6, in, n, NULL, a);
		uint32_t s1 = 1, s2 = 0;
		for (size_t i = 0; i < n; i++)
			s1 = (s1 + in[i]) % 65521, s2 = (s2 + s1) % 65521;
		if (k) {
			k += 2;
			out[k++] = s2 >> 8, out[k++] = s2, out[k++] = s1 >> 8, out[k++] = s1;
		}
	} else {
		k = compression_encode_buffer(out, cap, in, n, NULL, (compression_algorithm) a);
	}
	if (!k || k >= n) {
		out[0] = (type == 7 || type == 8) ? 0x06 : 0xff;
		memcpy(out + 1, in, n);
		k = n + 1;
	}
	return k;
}

static int one(const char* dir, uint32_t type, const unsigned char* data, size_t n)
{
	char path[1024];
	snprintf(path, sizeof path, "%s/decmpfs-%u-%zu", dir, type, n);
	unlink(path);
	int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0644);
	size_t cap = n + n / 8 + 4096;
	unsigned char* x = malloc(16 + cap);
	uint64_t size = n;
	memcpy(x, "fpmc", 4);
	memcpy(x + 4, &type, 4);
	memcpy(x + 8, &size, 8);
	size_t xn = 16;
	if (type % 2) {
		xn += pack(x + 16, cap, data, n, type);
	} else {
		size_t chunks = (n + CHUNK - 1) / CHUNK, rn = 4 * (chunks + 1);
		unsigned char* r = malloc(rn + n + chunks + 4096 * chunks);
		for (size_t i = 0; i < chunks; i++) {
			uint32_t o = (uint32_t) rn;
			memcpy(r + 4 * i, &o, 4);
			size_t len = n - i * CHUNK < CHUNK ? n - i * CHUNK : CHUNK;
			rn += pack(r + rn, len + 4096, data + i * CHUNK, len, type);
		}
		uint32_t end = (uint32_t) rn;
		memcpy(r + 4 * chunks, &end, 4);
		fsetxattr(fd, "com.apple.ResourceFork", r, rn, 0, 0);
		free(r);
	}
	int ok = fsetxattr(fd, "com.apple.decmpfs", x, xn, 0, 0) == 0 && ftruncate(fd, 0) == 0 && fchflags(fd, UF_COMPRESSED) == 0;
	close(fd);
	free(x);
	unsigned char* back = malloc(n + 1);
	fd = open(path, O_RDONLY);
	ssize_t got = pread(fd, back, n + 1, 0);
	struct stat st;
	fstat(fd, &st);
	close(fd);
	ok = ok && got == (ssize_t) n && st.st_size == (off_t) n && !memcmp(back, data, n);
	printf("type %2u, %6zu bytes: read %zd, %s\n", type, n, got, ok ? "ok" : "WRONG");
	free(back);
	unlink(path);
	return !ok;
}

int main(int argc, char** argv)
{
	const char* dir = argc > 1 ? argv[1] : "/tmp";
	// 3 chunks: text, then bytes nothing compresses (kept uncompressed), then text again (shorter)
	size_t n = 2 * CHUNK + 5000;
	unsigned char* data = malloc(n);
	uint32_t s = 7;
	for (size_t i = 0; i < n; i++) {
		s = s * 1103515245 + 12345;
		data[i] = (i >= CHUNK && i < 2 * CHUNK) ? (unsigned char) (s >> 24) : "x86sim decmpfs probe "[i % 21];
	}
	int bad = 0;
	uint32_t inl[] = {3, 7, 11, 13}, fork[] = {8, 12, 14};
	for (int i = 0; i < 4; i++)
		bad += one(dir, inl[i], data, 2300);
	for (int i = 0; i < 3; i++)
		bad += one(dir, fork[i], data, n);
	// UF_COMPRESSED on a plain file
	char path[1024];
	snprintf(path, sizeof path, "%s/decmpfs-plain", dir);
	int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0644);
	write(fd, "plain data", 10);
	int r = fchflags(fd, UF_COMPRESSED);
	struct stat st;
	fstat(fd, &st);
	char b[16] = {0};
	pread(fd, b, sizeof b - 1, 0);
	close(fd);
	unlink(path);
	int ok = r == 0 && !(st.st_flags & UF_COMPRESSED) && !strcmp(b, "plain data");
	printf("plain file: fchflags %d, flag kept %s, read \"%s\", %s\n", r, (st.st_flags & UF_COMPRESSED) ? "yes" : "no", b, ok ? "ok" : "WRONG");
	bad += !ok;
	printf("decmpfs: %d failed\n", bad);
	return bad != 0;
}
