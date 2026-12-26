// x86Sim (Web Inspector) on a retail device: webinspectord's debugger socket. A simulator's webinspectord listens on a
// launchd socket, which simshim.c binds at X86SIM_RWI_SOCKET instead (shim_rwi_listen); a real iOS's makes no listener:
// it takes its debuggers from lockdownd (+[_RWIRelayClientTCPConnection connectionFromLockdownCheckinWithInfo:delegate:],
// WebInspector.framework, iOS 27.3.1). So once its relay is set up (-[RWIRelay setup]) this listens at
// X86SIM_RWI_SOCKET (core retail/guest.rs) and hands each connection to the relay as lockdown's are: an _RWITCPConnection
// on the socket, an _RWIRelayClientTCPConnection on that (the relay its delegate), -addPendingClientConnection:. The
// messages on it are the same as on a simulator's socket; the launcher's RWI client (core rwi.rs) connects from the
// host through the device's root.
#include "simshim_log.h"
#include <dispatch/dispatch.h>
#include <errno.h>
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <objc/message.h>
#include <objc/runtime.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#define MSG(ret, ...) ((ret (*)(__VA_ARGS__)) objc_msgSend)
extern void* objc_autoreleasePoolPush(void);
extern void objc_autoreleasePoolPop(void*);

static void (*rwi_setup_orig)(id, SEL);
static id rwi_relay;
static int rwi_listener = -1;

// a debugger connected (on the main queue, where the relay works)
static void rwi_accept(void* unused)
{
	(void) unused;
	int fd = accept(rwi_listener, NULL, NULL);
	if (fd < 0)
		return;
	fcntl(fd, F_SETFD, FD_CLOEXEC);
	void* pool = objc_autoreleasePoolPush();
	id tcp = MSG(id, id, SEL)((id) objc_getClass("_RWITCPConnection"), sel_registerName("alloc"));
	tcp = tcp ? MSG(id, id, SEL, id, int)(tcp, sel_registerName("initWithServer:socket:"), nil, fd) : nil;
	id c = tcp ? MSG(id, id, SEL, id, id)((id) objc_getClass("_RWIRelayClientTCPConnection"), sel_registerName("connectionFromTCPConnection:delegate:"), tcp, rwi_relay) : nil;
	if (c)
		MSG(void, id, SEL, id)(rwi_relay, sel_registerName("addPendingClientConnection:"), c);
	else {
		shim_logf("simshim: webinspectord: no relay connection for a debugger\n");
		if (!tcp)
			close(fd);
	}
	if (tcp)
		MSG(void, id, SEL)(tcp, sel_registerName("release"));
	objc_autoreleasePoolPop(pool);
}

static void rwi_listen(const char* path)
{
	struct sockaddr_un a;
	memset(&a, 0, sizeof a);
	a.sun_family = AF_UNIX;
	strlcpy(a.sun_path, path, sizeof a.sun_path);
	unlink(path);
	int s = socket(AF_UNIX, SOCK_STREAM, 0);
	if (s < 0 || bind(s, (struct sockaddr*) &a, sizeof a) < 0 || listen(s, 16) < 0) {
		shim_logf("simshim: webinspectord socket %s: %s\n", path, strerror(errno));
		if (s >= 0)
			close(s);
		return;
	}
	fcntl(s, F_SETFD, FD_CLOEXEC);
	rwi_listener = s;
	dispatch_source_t src = dispatch_source_create(DISPATCH_SOURCE_TYPE_READ, (uintptr_t) s, 0, dispatch_get_main_queue());
	dispatch_source_set_event_handler_f(src, rwi_accept);
	dispatch_resume(src);
	shim_logf("simshim: webinspectord listens on %s\n", path);
}

static void rwi_setup(id self, SEL sel)
{
	rwi_setup_orig(self, sel);
	if (rwi_relay)
		return;
	rwi_relay = MSG(id, id, SEL)(self, sel_registerName("retain"));
	rwi_listen(getenv("X86SIM_RWI_SOCKET"));
}

static void rwi_added(const struct mach_header* mh, intptr_t slide)
{
	static int done;
	(void) mh, (void) slide;
	Class c = done ? Nil : objc_getClass("RWIRelay");
	Method m = c ? class_getInstanceMethod(c, sel_registerName("setup")) : NULL;
	if (!m)
		return;
	done = 1;
	rwi_setup_orig = (void (*)(id, SEL)) method_setImplementation(m, (IMP) rwi_setup);
}

// webinspectord alone (X86SIM_RWI_SOCKET is every program's: ikernel's --system-env)
__attribute__((constructor)) static void rwi_init(void)
{
	const char* path = getenv("X86SIM_RWI_SOCKET");
	char exe[1024];
	uint32_t n = sizeof exe;
	const char* b = _NSGetExecutablePath(exe, &n) == 0 ? strrchr(exe, '/') : NULL;
	if (path && *path && strlen(path) < sizeof(((struct sockaddr_un*) 0)->sun_path) && b && !strcmp(b, "/webinspectord"))
		_dyld_register_func_for_add_image(rwi_added);
}
