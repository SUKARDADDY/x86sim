// x86Sim simulator shim, part of libsimshim: file system compression (decmpfs), which APFS has and the Linux files
// here have not.
//
// A file system compressed file (UF_COMPRESSED) keeps its data in its "com.apple.decmpfs" extended attribute (a 16-byte
// header: 'cmpf', the compression type, the file's size; a small file's compressed data after it) or in its resource
// fork (64 KiB chunks behind a table of offsets), with an empty data fork, and the kernel decompresses it on every read.
// Darling stores the flag and the attributes, but nothing decompresses: AppleArchive's asset extractor (MobileAsset's
// STExtractionService for UAF assets) writes each entry whose archive flags carry UF_COMPRESSED that way, read it back
// for its error correction check and found 0 bytes ("Input buffer size mismatch: expected N B, got 0 B"), so visionOS's
// Siri assets never installed (#730). Here setting UF_COMPRESSED on a file with such a header decompresses it into the
// data fork with the guest's own libcompression and drops the header and resource fork; the flag is not kept, as APFS
// keeps none on a file without the header. Types: 1 (stored), 3 (zlib), 7 / 8 (LZVN), 11 / 12 (LZFSE), 13 / 14
// (LZBITMAP), odd in the attribute, even in the resource fork. Other types (4: zlib in a classic resource fork,
// dataless files) are left to the file system as before.
#include "simshim_real.h"
#include <compression.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/xattr.h>
#include <unistd.h>

#define DYLD_INTERPOSE(_replacement, _replacee) \
	__attribute__((used)) static struct { const void* replacement; const void* replacee; } _interpose_##_replacee \
	__attribute__((section("__DATA,__interpose"))) = { (const void*) (unsigned long) &_replacement, (const void*) (unsigned long) &_replacee };

enum { CHUNK = 65536 };
enum { NONE, EXPANDED, OTHER };  // decmpfs_expand: no header, decompressed into the data fork, a type not handled here
static const compression_algorithm kLZVN = (compression_algorithm) 0x900;  // libcompression's LZVN (not in its header)

// an extended attribute of fd, malloc'd (*len its size), or NULL
static unsigned char* xattr(int fd, const char* name, size_t* len)
{
	ssize_t n = fgetxattr(fd, name, NULL, 0, 0, XATTR_SHOWCOMPRESSION);
	unsigned char* p = n > 0 ? malloc(n) : NULL;
	if (p && fgetxattr(fd, name, p, n, 0, XATTR_SHOWCOMPRESSION) != n) {
		free(p);
		p = NULL;
	}
	*len = p ? (size_t) n : 0;
	return p;
}

// one block into dst (exactly want bytes); a block kept uncompressed starts with the type's marker byte
static int block(unsigned char* dst, size_t want, const unsigned char* src, size_t n, compression_algorithm a, unsigned char stored)
{
	if (n && src[0] == stored) {
		if (n - 1 != want)
			return -1;
		memcpy(dst, src + 1, want);
		return 0;
	}
	if (a == COMPRESSION_ZLIB) {  // a zlib stream: skip its 2-byte header (libcompression's zlib is raw deflate)
		if (n < 2)
			return -1;
		src += 2;
		n -= 2;
	}
	return compression_decode_buffer(dst, want, src, n, NULL, a) == want ? 0 : -1;
}

// NONE, EXPANDED or OTHER, or -1 for a corrupt one (errno EINVAL)
static int decmpfs_expand(int fd)
{
	size_t hn, rn = 0;
	unsigned char* h = xattr(fd, "com.apple.decmpfs", &hn);
	uint32_t magic = 0, type = 0;
	uint64_t size = 0;
	if (h && hn >= 16) {
		memcpy(&magic, h, 4);
		memcpy(&type, h + 4, 4);
		memcpy(&size, h + 8, 8);
	}
	if (!h || magic != 0x636d7066 /* 'cmpf' */) {
		free(h);
		return h ? OTHER : NONE;
	}
	int rsrc = type == 8 || type == 12 || type == 14;
	if (!(type == 1 || type == 3 || type == 7 || type == 11 || type == 13 || rsrc) || size > ((uint64_t) 1 << 34)) {
		free(h);
		return OTHER;
	}
	compression_algorithm a = type == 3 ? COMPRESSION_ZLIB : type <= 8 ? kLZVN : type <= 12 ? COMPRESSION_LZFSE : COMPRESSION_LZBITMAP;
	unsigned char stored = type <= 8 && type != 3 ? 0x06 : 0xff;
	unsigned char* out = malloc(size ? size : 1);
	unsigned char* r = NULL;
	int bad = !out;
	if (!bad && type == 1) {
		bad = hn - 16 != size;
		if (!bad)
			memcpy(out, h + 16, size);
	} else if (!bad && !rsrc) {
		bad = block(out, size, h + 16, hn - 16, a, stored);
	} else if (!bad) {
		// a table of n + 1 little-endian offsets (the first is the table's size), chunk i from entry i to entry i + 1,
		// each CHUNK bytes decompressed (the last one the rest)
		r = xattr(fd, "com.apple.ResourceFork", &rn);
		uint64_t chunks = (size + CHUNK - 1) / CHUNK;
		uint32_t first = 0;
		if (r && rn >= 4)
			memcpy(&first, r, 4);
		bad = !r || first != 4 * (chunks + 1) || first > rn;
		for (uint64_t i = 0; !bad && i < chunks; i++) {
			uint32_t o[2];
			memcpy(o, r + 4 * i, 8);
			uint64_t at = i * CHUNK, want = size - at < CHUNK ? size - at : CHUNK;
			bad = o[0] > o[1] || o[1] > rn || block(out + at, want, r + o[0], o[1] - o[0], a, stored);
		}
	}
	if (!bad)
		bad = pwrite(fd, out, size, 0) != (ssize_t) size || ftruncate(fd, size) != 0;
	if (!bad) {
		fremovexattr(fd, "com.apple.decmpfs", XATTR_SHOWCOMPRESSION);
		if (r)
			fremovexattr(fd, "com.apple.ResourceFork", XATTR_SHOWCOMPRESSION);
	}
	free(h);
	free(r);
	free(out);
	if (bad) {
		errno = EINVAL;
		return -1;
	}
	return EXPANDED;
}

static int shim_fchflags(int fd, unsigned int flags)
{
	if (flags & UF_COMPRESSED) {
		int r = decmpfs_expand(fd);
		if (r < 0)
			return -1;
		if (r != OTHER)
			flags &= ~UF_COMPRESSED;
	}
	return SHIM_REAL(fchflags)(fd, flags);
}
DYLD_INTERPOSE(shim_fchflags, fchflags)

static int shim_chflags(const char* path, unsigned int flags)
{
	int fd = (flags & UF_COMPRESSED) ? open(path, O_RDWR | O_CLOEXEC) : -1;
	if (fd < 0)
		return SHIM_REAL(chflags)(path, flags);
	int r = shim_fchflags(fd, flags), e = errno;
	close(fd);
	errno = e;
	return r;
}
DYLD_INTERPOSE(shim_chflags, chflags)
