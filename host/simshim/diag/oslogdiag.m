// x86Sim: diagnostic shim: os_log messages to a file, without logd/diagnosticd.
// With X86SIM_NODT (OS_ACTIVITY_MODE=disable) os_log is off; DT mode streams to diagnosticd and blocks
// senders when it stalls. This interposes os_log_type_enabled (true) and _os_log_impl & co. and formats
// the message itself (scalars, strings, objects via -description; privacy annotations ignored).
// Only in processes named in X86SIM_OSLOG or data/oslog.filter (comma-separated program names, or "all").
// Log: data/var/log/oslog.<prog>.<pid>.log
#import <Foundation/Foundation.h>
#include "diagpath.h" // x86Sim: X86SIM_DATA_DIR (the device data directory, set by build/mac-build-diag.sh)
#include <os/log.h>
#include <fcntl.h>
#include <unistd.h>
#include <string.h>
#include <stdlib.h>
#include <stdarg.h>
#include <pthread.h>
#include <objc/message.h>
#include <objc/runtime.h>
#include <dlfcn.h>
#include <mach-o/dyld.h>
#include <mach-o/getsect.h>
#include <sys/mman.h>
extern const void* _dyld_get_shared_cache_range(size_t* length); // (libdyld; not in the public headers)

#define DYLD_INTERPOSE(_replacement, _replacee) \
	__attribute__((used)) static struct { const void* replacement; const void* replacee; } _interpose_##_replacee \
	__attribute__((section("__DATA,__interpose"))) = { (const void*) (unsigned long) &_replacement, (const void*) (unsigned long) &_replacee };

extern void _os_log_impl(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size);
extern void _os_log_error_impl(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size);
extern void _os_log_fault_impl(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size);
extern void _os_log_debug_impl(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size);
// the same four under other C names, without the not_tail_called os/log.h gives them, for the tail calls at the end
extern void real_os_log_impl(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size) __asm__("__os_log_impl");
extern void real_os_log_error_impl(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size) __asm__("__os_log_error_impl");
extern void real_os_log_fault_impl(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size) __asm__("__os_log_fault_impl");
extern void real_os_log_debug_impl(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size) __asm__("__os_log_debug_impl");

static int enabled = -1, fd = -1;
static __thread int busy;

static int on(void)
{
	if (enabled < 0) {
		const char* e = getenv("X86SIM_OSLOG");
		static char fbuf[1024];
#ifdef SIMSHIM_OSLOG
		// x86Sim: built into libsimshim (build/mac-build-arm64-shims.sh simshim) for `x86sim launch --oslog` / `x86sim log
		// stream --app`: only the environment (X86SIM_OSLOG, set for one app through FrontBoard's debug options;
		// DYLD_INSERT_LIBRARIES given that way is replaced by launchd's), log directory X86SIM_OSLOG_DIR
		const char* dir = getenv("X86SIM_OSLOG_DIR");
		if (!dir) e = NULL;
#else
		static char dirbuf[1100]; snprintf(dirbuf, sizeof(dirbuf), "%s/var/log", diag_data_dir());
		const char* dir = dirbuf;
		if (!e) {
			// or the first line of data/oslog.filter (jobs launched by runningboard don't get our environment)
			char fp[1100]; snprintf(fp, sizeof(fp), "%s/oslog.filter", diag_data_dir());
			int ffd = open(fp, O_RDONLY);
			if (ffd >= 0) { ssize_t n = read(ffd, fbuf, sizeof(fbuf) - 1); close(ffd); if (n > 0) { fbuf[n] = 0; fbuf[strcspn(fbuf, "\n")] = 0; e = fbuf; } }
		}
#endif
		const char* me = getprogname();
		int en = 0;
		if (e && me) {
			if (!strcmp(e, "all")) en = 1;
			else {
				char tmp[1024]; strlcpy(tmp, e, sizeof(tmp));
				for (char* t = strtok(tmp, ","); t; t = strtok(NULL, ",")) if (!strcmp(t, me)) en = 1;
			}
		}
		if (en) {
			char p[1024];
			snprintf(p, sizeof(p), "%s/oslog.%s.%d.log", dir, me, getpid());
			fd = open(p, O_WRONLY | O_CREAT | O_APPEND, 0644);
		}
		enabled = en && fd >= 0;
	}
	return enabled;
}

static bool d_enabled(os_log_t log, os_log_type_t type)
{
	if (on()) return true;
	return os_log_type_enabled(log, type);
}
DYLD_INTERPOSE(d_enabled, os_log_type_enabled)

static void format(char* out, size_t outsz, const char* fmt, const uint8_t* buf, uint32_t size)
{
	size_t o = 0;
	const uint8_t* p = buf + 2;
	const uint8_t* end = buf + size;
	int nargs = size >= 2 ? buf[1] : 0, used = 0;
#define PUT(...) do { if (o < outsz) o += snprintf(out + o, outsz - o, __VA_ARGS__); } while (0)
	for (const char* f = fmt; *f && o < outsz - 1; f++) {
		if (*f != '%') { out[o++] = *f; out[o] = 0; continue; }
		if (f[1] == '%') { out[o++] = '%'; out[o] = 0; f++; continue; }
		// spec: %[{annot}][flags][width][.prec][len]conv
		const char* s = f + 1;
		if (*s == '{') { while (*s && *s != '}') s++; if (*s) s++; }
		char spec[32]; size_t k = 0; spec[k++] = '%';
		while (*s && strchr("-+ #0123456789.*", *s) && k < 20) spec[k++] = *s++;
		while (*s && strchr("hlqjztL", *s) && k < 26) spec[k++] = *s++;
		char conv = *s;
		if (!conv) break;
		spec[k++] = conv; spec[k] = 0;
		f = s;
		// skip count args (precision/width '*' or %.*P)
		const uint8_t* a = NULL; uint8_t desc = 0, asz = 0;
		while (used < nargs && p + 2 <= end) {
			desc = p[0]; asz = p[1]; a = p + 2; p += 2 + asz; used++;
			if ((desc >> 4) == 1) { a = NULL; continue; } // count
			break;
		}
		if (!a) { PUT("<?>"); continue; }
		int type = desc >> 4;
		if (desc & 0x1 && type != 0) { /* private */ }
		switch (conv) {
		case 'd': case 'i': case 'u': case 'x': case 'X': case 'o': case 'c': {
			long long v = 0;
			if (asz == 1) v = *(int8_t*) a; else if (asz == 2) v = *(int16_t*) a; else if (asz == 4) v = *(int32_t*) a; else if (asz == 8) v = *(int64_t*) a;
			char sp2[40]; size_t j = 0; sp2[j++] = '%';
			for (size_t q = 1; q < k - 1 && j < 30; q++) if (!strchr("hlqjztL*", spec[q])) sp2[j++] = spec[q];
			sp2[j++] = 'l'; sp2[j++] = 'l'; sp2[j++] = conv == 'c' ? 'd' : conv; sp2[j] = 0;
			PUT(sp2, v);
			break;
		}
		case 'f': case 'g': case 'e': {
			double v = asz == 8 ? *(double*) a : 0;
			PUT("%g", v);
			break;
		}
		case 's': {
			const char* str = asz == 8 && type == 2 ? *(const char**) a : NULL;
			PUT("%s", str ? str : "(null)");
			break;
		}
		case '@': {
			// only an object argument (os_log's type nibble 4): another kind here means the format and the
			// arguments disagree (a private/redacted or count argument), and its bits are no object pointer
			id obj = asz == 8 && type == 4 ? *(__unsafe_unretained id*) a : nil;
			if (type != 4) { PUT("<arg type %d>", type); break; }
			const char* d = "(null)";
			@try { if (obj) d = [[obj description] UTF8String]; } @catch (id e) { d = "<exc>"; }
			PUT("%s", d ? d : "(null)");
			break;
		}
		case 'p': PUT("%p", asz == 8 ? *(void**) a : NULL); break;
		case 'P': PUT("<data>"); break;
		case 'm': PUT("<errno>"); break;
		default: PUT("<%c>", conv); break;
		}
	}
	out[o < outsz ? o : outsz - 1] = 0;
}

// one line of the log, in one write() (O_APPEND)
static void put(os_log_type_t type, const char* out)
{
	static __thread char* line;
	if (!line) line = malloc(8400);
	if (line) {
		struct timeval tv; gettimeofday(&tv, NULL);
		int n = snprintf(line, 8400, "%ld.%03d [%x] %s%s\n", (long) tv.tv_sec % 100000, (int) tv.tv_usec / 1000,
			(unsigned) pthread_mach_thread_np(pthread_self()),
			type == OS_LOG_TYPE_ERROR ? "E: " : type == OS_LOG_TYPE_FAULT ? "F: " : "", out);
		write(fd, line, n < 8400 ? n : 8399);
		// x86Sim: call stack for messages containing the first line of data/oslog.bt (max 8 per process)
		static char bt[256]; static int btinit, btn;
#ifndef SIMSHIM_OSLOG
		if (!btinit) { btinit = 1; char bp[1100]; snprintf(bp, sizeof(bp), "%s/oslog.bt", diag_data_dir()); int bfd = open(bp, O_RDONLY);
			if (bfd >= 0) { ssize_t k = read(bfd, bt, sizeof(bt) - 1); close(bfd); if (k > 0) { bt[k] = 0; char* nl = strchr(bt, '\n'); if (nl) *nl = 0; } } }
		if (bt[0] && btn < 8 && strstr(out, bt)) { btn++; const char* st = [[[NSThread callStackSymbols] description] UTF8String]; write(fd, st, strlen(st)); write(fd, "\n", 1); }
#else
		(void) bt; (void) btinit; (void) btn;
#endif
	}
}

static void emit(os_log_t log, os_log_type_t type, const char* fmt, uint8_t* buf, uint32_t size)
{
	if (busy || !on()) return;
	busy = 1;
	// no lock: formatting calls -description, which may take locks other logging threads hold
	static __thread char* out;
	if (!out) out = malloc(8192);
	if (out) {
		@autoreleasepool {
			format(out, 8192, fmt, buf, size);
			put(type, out);
		}
	}
	busy = 0;
}

// x86Sim: NSLog, which many apps log with alone: Foundation takes it to logd by a way that does not pass the os_log
// functions below, so it is formatted here too, then passed on (to logd, and to stderr where `launch --console` reads
// it); `busy` keeps it to one line should it pass them. Only in a process whose os_log goes to the file, at run time:
// a static interpose would bind NSLog in every process, launchd too on a retail device, where the loader is, and
// dyld_dynamic_interpose leaves an image's pointers bound at its load as they are. So in each image outside the shared
// cache (the app, its frameworks) its pointers to NSLog / NSLogv (__got, __auth_got) are made ours.
static void (*real_nslogv)(id, va_list);
static void nslog_line(id format, va_list args)
{
	if (busy || !format || !on()) return;
	busy = 1;
	@autoreleasepool {
		id s = ((id (*)(id, SEL))objc_msgSend)((id) objc_getClass("NSString"), sel_registerName("alloc"));
		s = ((id (*)(id, SEL, id, va_list))objc_msgSend)(s, sel_registerName("initWithFormat:arguments:"), format, args);
		const char* t = ((const char* (*)(id, SEL))objc_msgSend)(s, sel_registerName("UTF8String"));
		if (t) put(OS_LOG_TYPE_DEFAULT, t);
		((void (*)(id, SEL))objc_msgSend)(s, sel_registerName("release"));
	}
	busy = 0;
}
static void d_nslogv(id format, va_list args)
{
	va_list copy;
	va_copy(copy, args);
	nslog_line(format, copy);
	va_end(copy);
	busy++;
	real_nslogv(format, args);
	busy--;
}
static void d_nslog(id format, ...)
{
	va_list a, b;
	va_start(a, format);
	va_copy(b, a);
	nslog_line(format, b);
	va_end(b);
	busy++;
	real_nslogv(format, a);
	busy--;
	va_end(a);
}
static void* real_nslog;
static void nslog_section(const struct mach_header* mh, const char* seg, const char* sect)
{
	unsigned long size = 0;
	void** p = (void**) getsectiondata((const struct mach_header_64*) mh, seg, sect, &size);
	for (unsigned long i = 0; p && i < size / sizeof(void*); i++) {
		void* to = p[i] == real_nslog ? (void*) d_nslog : p[i] == (void*) real_nslogv ? (void*) d_nslogv : NULL;
		if (!to) continue;
		uintptr_t page = (uintptr_t) &p[i] & ~(uintptr_t) (getpagesize() - 1);
		if (mprotect((void*) page, getpagesize(), PROT_READ | PROT_WRITE) == 0) p[i] = to;
	}
}
static void nslog_image(const struct mach_header* mh, intptr_t slide)
{
	(void) slide;
	size_t size = 0;
	const char* cache = _dyld_get_shared_cache_range(&size);
	if (cache && (const char*) mh >= cache && (const char*) mh < cache + size) return;
	nslog_section(mh, "__DATA_CONST", "__got");
	nslog_section(mh, "__DATA_CONST", "__auth_got");
	nslog_section(mh, "__DATA", "__got");
}
__attribute__((constructor)) static void nslog_init(void)
{
	if (!on()) return;
	real_nslog = dlsym(RTLD_DEFAULT, "NSLog");
	real_nslogv = dlsym(RTLD_DEFAULT, "NSLogv");
	if (real_nslog && real_nslogv) _dyld_register_func_for_add_image(nslog_image);
}

// x86Sim: libtrace's _os_log_impl & co. take their caller from x30 (`mov x6, x30` before _os_log, iOS 27.2's
// libsystem_trace) and record it as the message's sender: `log` looks the format string up in the uuidtext of the image
// that address is in. A plain call from here made libsimshim every message's sender: messages from images outside the
// dyld cache (frameworks on disk such as AlarmKitCore in mobiletimerd or RunningBoard in runningboardd) came out
// "<compose failure [UUID]>" under "(libsimshim.dylib)", and the cache's (found by their offset in the cache) without
// their image name. A tail call leaves the caller's x30 in place (musttail: a branch at any optimization level).
static void d_impl(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size)
{
	if (on()) {
		emit(log, type, format, buf, size); // not the real one too: it crashes on a forced-enabled log
		return;
	}
	__attribute__((musttail)) return real_os_log_impl(dso, log, type, format, buf, size);
}
DYLD_INTERPOSE(d_impl, _os_log_impl)
static void d_error(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size)
{
	if (on()) {
		emit(log, OS_LOG_TYPE_ERROR, format, buf, size);
		return;
	}
	__attribute__((musttail)) return real_os_log_error_impl(dso, log, type, format, buf, size);
}
DYLD_INTERPOSE(d_error, _os_log_error_impl)
static void d_fault(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size)
{
	if (on()) {
		emit(log, OS_LOG_TYPE_FAULT, format, buf, size);
		return;
	}
	__attribute__((musttail)) return real_os_log_fault_impl(dso, log, type, format, buf, size);
}
DYLD_INTERPOSE(d_fault, _os_log_fault_impl)
static void d_debug(void* dso, os_log_t log, os_log_type_t type, const char* format, uint8_t* buf, uint32_t size)
{
	if (on()) {
		emit(log, type, format, buf, size);
		return;
	}
	__attribute__((musttail)) return real_os_log_debug_impl(dso, log, type, format, buf, size);
}
DYLD_INTERPOSE(d_debug, _os_log_debug_impl)
