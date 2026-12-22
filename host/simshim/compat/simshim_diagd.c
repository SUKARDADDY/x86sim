// x86Sim: diagnosticd without a Mac to forward to.
//
// Apple's simulator shows a phone's os_log in the Mac's Console: the phone's diagnosticd registers itself as a client
// that streams everything and hands each message to the Mac's diagnosticd over /private/var/run/.sim_diagnosticd_socket.
// While any client streams, every process sends diagnosticd a copy of every message (besides the one logd stores). No
// such socket exists on Linux: each copy was sent, decoded, and dropped after a failed connect(), ~100 s of CPU a boot.
// main() ends "activate the listener; register that client; dispatch_main()", so the listener's activation goes on to
// dispatch_main() itself. Clients that do stream (`log stream`, testmanagerd's signposts) connect to the listener as
// before. A diagnosticd whose code after the activation is not those two calls is left alone.
//
// Processes learn what is streamed from diagnosticd's filter file, and it removes the file when nobody streams. In the
// simulator's libsystem_trace no file means "stream everything" (mode 0xb, flags 7), so the file stays, saying nothing
// is ("global" = mode << 32 | flags << 16). Info messages are on without it: a log's level allows them by default.
#include "simshim_log.h"
#include "simshim_real.h"
#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <errno.h>
#include <limits.h>
#include <notify.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static bool forwards(void)   // this diagnosticd has a Mac to forward to, or is not diagnosticd
{
	return strcmp(getprogname(), "diagnosticd") || !access("/private/var/run/.sim_diagnosticd_socket", F_OK);
}

static const char g_filter[] = "/com.apple.diagnosticd.filter.plist";

static bool write_empty_filter(const char* path)
{
	static const char none[] =
		"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>global</key><integer>0</integer></dict></plist>\n";
	char tmp[PATH_MAX];
	snprintf(tmp, sizeof tmp, "%s.x86sim", path);
	FILE* f = fopen(tmp, "w");
	const bool ok = f && fputs(none, f) >= 0;
	return f && !fclose(f) && ok && !rename(tmp, path);
}

static int shim_diagd_unlink(const char* path)
{
	const size_t n = path ? strlen(path) : 0, k = sizeof g_filter - 1;
	if (n >= k && !strcmp(path + n - k, g_filter) && !forwards() && write_empty_filter(path))
		return 0;
	return SHIM_REAL(unlink)(path);
}
DYLD_INTERPOSE(shim_diagd_unlink, unlink)

typedef struct _xpc_connection_s* xpc_connection_t;
extern void xpc_connection_activate(xpc_connection_t c);

static const uint32_t* bl_target(const uint32_t* at)
{
	if (*at >> 26 != 0x25)   // bl
		return NULL;
	return at + ((int32_t) (*at << 6) >> 6);
}

// what an import stub ("adrp x16, page; ldr x16, [x16, #off]; br x16") jumps to
static void* stub_target(const uint32_t* s)
{
	if (!s || (s[0] & 0x9f00001f) != 0x90000010 || (s[1] & 0xffc003ff) != 0xf9400210 || s[2] != 0xd61f0200)
		return NULL;
	const int64_t pages = (int32_t) ((((s[0] >> 5) & 0x7ffff) << 2 | ((s[0] >> 29) & 3)) << 11) >> 11;
	return *(void**) (((uintptr_t) s & ~0xfffull) + pages * 4096 + ((s[1] >> 10) & 0xfff) * 8);
}

static void shim_xpc_connection_activate(xpc_connection_t c)
{
	SHIM_REAL(xpc_connection_activate)(c);
	if (!pthread_main_np() || forwards())
		return;
	const uint32_t* next = __builtin_return_address(0);
	if (!bl_target(next) || stub_target(bl_target(next + 1)) != (void*) dispatch_main) {
		shim_logf("simshim: diagnosticd: another main(); its log forwarding stays on\n");
		return;
	}
	// the last boot's filter, or none on a new phone; then the processes started before us read it again
	const char* (*dir)(void) = dlsym(RTLD_DEFAULT, "_os_trace_prefsdir_path");
	const char* d = dir ? dir() : NULL;
	char path[PATH_MAX];
	snprintf(path, sizeof path, "%s%s", d ? d : "", g_filter);
	if (d)
		mkdir(d, 0755);
	if (!d || !write_empty_filter(path))
		shim_logf("simshim: diagnosticd: cannot write %s (%s): every process keeps sending it its log\n", path, d ? strerror(errno) : "no directory");
	notify_post("com.apple.system.logging.prefschanged");
	dispatch_main();
}
DYLD_INTERPOSE(shim_xpc_connection_activate, xpc_connection_activate)
