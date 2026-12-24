// x86Sim simulator shim, injected into every simulator process (mksimdevice).
// Stands in for host services a Linux host does not provide:
//
// - System power: IORegisterForSystemPower needs IOPMrootDomain, which Darling's
//   iokitd lacks. Return a working registration whose notification port never fires
//   (the "machine" never sleeps). Interposition only reaches callers outside the dyld
//   shared cache (plugins, daemons' own code), which is where these calls come from.
#include "simshim_real.h"
#include "simshim_log.h"
#include "playing.h"
#include <IOKit/IOKitLib.h>
#include <TargetConditionals.h>
#include <Block.h>
#include <CoreFoundation/CoreFoundation.h>
#include <bsm/audit.h>
#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <mach-o/getsect.h>
#include <mach/mach.h>
#include <objc/message.h>
#include <mach/mach_time.h>
#include <time.h>
#include <objc/runtime.h>
#include <pthread.h>
#include <pwd.h>
#include <semaphore.h>
#include <sqlite3.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <libkern/OSCacheControl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/sysctl.h>
#include <sys/un.h>
#include <unistd.h>
#include <stdarg.h>
#include <xpc/xpc.h>

// simshim_log.h: the translator's log of this process (the file libarm64jit names <exe>.<pid>.log), else stderr
void shim_log(const char* line, size_t n)
{
	const char* dir = getenv("X86SIM_A64_LOG");
	char exe[1024], path[1536];
	uint32_t len = sizeof(exe);
	int fd = -1;
	if (dir && *dir && _NSGetExecutablePath(exe, &len) == 0) {
		static int made;
		if (!made) {
			made = 1;
			mkdir(dir, 0777);
		}
		const char* b = strrchr(exe, '/');
		snprintf(path, sizeof(path), "%s/%s.%d.log", dir, b ? b + 1 : exe, (int) getpid());
		fd = open(path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0644);
	}
	if (fd < 0) {
		write(2, line, n);
		return;
	}
	write(fd, line, n);
	close(fd);
}

void shim_logf(const char* fmt, ...)
{
	char line[1024];
	va_list ap;
	va_start(ap, fmt);
	int n = vsnprintf(line, sizeof(line), fmt, ap);
	va_end(ap);
	if (n > 0)
		shim_log(line, (size_t) n < sizeof(line) ? (size_t) n : sizeof(line) - 1);
}

typedef void (*IOServiceInterestCallback)(void* refcon, io_service_t service, uint32_t messageType, void* messageArgument);
extern io_connect_t IORegisterForSystemPower(void* refcon, IONotificationPortRef* thePortRef,
	IOServiceInterestCallback callback, io_object_t* notifier);
extern IOReturn IODeregisterForSystemPower(io_object_t* notifier);
extern IOReturn IOAllowPowerChange(io_connect_t kernelPort, intptr_t notificationID);

// x86Sim (Speed 24): the fake ports are dead names, and IOServiceClose / IOObjectRelease on them succeed here. They
// are MIG calls to the object's port; while this process held the receive right, nothing ever replied. iOS 27.2's
// NSURLSession closes its system-power connection with IOServiceClose when a session is invalidated, so geod's
// session queue blocked for good, and Maps waited for geod at launch (black screen, SpringBoard waiting on Maps).
static mach_port_t fake_ports[64];
static int fake_nports;
static mach_port_t fake_port(void)
{
	mach_port_t port = MACH_PORT_NULL;
	if (mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &port) == KERN_SUCCESS) {
		mach_port_insert_right(mach_task_self(), port, port, MACH_MSG_TYPE_MAKE_SEND);
		// a dead name: a MIG request on it (io_service_close, io_object_release, ... from code the interposers below
		// don't reach, inside the shared cache) fails at once instead of waiting for a reply nobody sends
		mach_port_mod_refs(mach_task_self(), port, MACH_PORT_RIGHT_RECEIVE, -1);
	}
	int i = __atomic_fetch_add(&fake_nports, 1, __ATOMIC_RELAXED);
	if (i < 64)
		fake_ports[i] = port;
	return port;
}
static int is_fake_port(mach_port_t port)
{
	if (port == MACH_PORT_NULL)
		return 0;
	int n = __atomic_load_n(&fake_nports, __ATOMIC_RELAXED);
	for (int i = 0; i < n && i < 64; i++)
		if (fake_ports[i] == port)
			return 1;
	return 0;
}
static IOReturn shim_IOServiceClose(io_connect_t connect)
{
	return is_fake_port(connect) ? kIOReturnSuccess : SHIM_REAL(IOServiceClose)(connect);
}
DYLD_INTERPOSE(shim_IOServiceClose, IOServiceClose)
static kern_return_t shim_IOObjectRelease(io_object_t object)
{
	return is_fake_port(object) ? KERN_SUCCESS : SHIM_REAL(IOObjectRelease)(object);
}
DYLD_INTERPOSE(shim_IOObjectRelease, IOObjectRelease)

static io_connect_t shim_IORegisterForSystemPower(void* refcon, IONotificationPortRef* thePortRef,
	IOServiceInterestCallback callback, io_object_t* notifier)
{
	io_connect_t real = SHIM_REAL(IORegisterForSystemPower)(refcon, thePortRef, callback, notifier);
	if (real != MACH_PORT_NULL)
		return real;
	if (thePortRef)
		*thePortRef = IONotificationPortCreate(MACH_PORT_NULL);
	if (notifier)
		*notifier = fake_port();
	return fake_port();
}
DYLD_INTERPOSE(shim_IORegisterForSystemPower, IORegisterForSystemPower)

static IOReturn shim_IODeregisterForSystemPower(io_object_t* notifier) { return kIOReturnSuccess; }
DYLD_INTERPOSE(shim_IODeregisterForSystemPower, IODeregisterForSystemPower)

static IOReturn shim_IOAllowPowerChange(io_connect_t kernelPort, intptr_t id) { return kIOReturnSuccess; }
DYLD_INTERPOSE(shim_IOAllowPowerChange, IOAllowPowerChange)

// libsystem_sim_kernel's csops_audittoken serves entitlement blobs itself but fails a short
// buffer with ENOENT instead of ERANGE (Darling's csops syscall gets it right), so libxpc gives up on
// any client whose entitlements exceed its first 0x408-byte guess (lsd: containermanagerd
// then refuses it). Route those ops through csops; the audit token names the same pid.
// Platforms 1: the same libSystem symbol under another name (tvOS/watchOS headers mark syscall() unavailable)
extern int x86sim_syscall(int, ...) __asm("_syscall");
static int is_entitlements_op(unsigned int ops)
{
	return ops == 7 /* CS_OPS_ENTITLEMENTS_BLOB */ || ops == 16 /* CS_OPS_DER_ENTITLEMENTS_BLOB */;
}
extern int csops_audittoken(pid_t pid, unsigned int ops, void* useraddr, size_t usersize, audit_token_t* token);
static int shim_csops_audittoken(pid_t pid, unsigned int ops, void* useraddr, size_t usersize, audit_token_t* token)
{
	if (is_entitlements_op(ops))
	{
		// the raw syscall: csops() in the simulator is libsystem_sim_kernel's own version
		int r = x86sim_syscall(169 /* SYS_csops */, pid, ops, useraddr, usersize);
		if (getenv("X86SIM_SHIMLOG"))
		{
			char line[128];
			int n = snprintf(line, sizeof(line), "simshim: csops_audittoken(%d, %u, %zu) -> %d errno %d\n", pid, ops, usersize, r, r ? errno : 0);
			shim_log(line, n);
		}
		return r;
	}
	return SHIM_REAL(csops_audittoken)(pid, ops, useraddr, usersize, token);
}
DYLD_INTERPOSE(shim_csops_audittoken, csops_audittoken)

// Same for plain csops() (Security's SecTask uses it): entitlement blobs via the syscall
extern int csops(pid_t pid, unsigned int ops, void* useraddr, size_t usersize);
static int shim_csops(pid_t pid, unsigned int ops, void* useraddr, size_t usersize)
{
	if (is_entitlements_op(ops))
		return x86sim_syscall(169 /* SYS_csops */, pid, ops, useraddr, usersize);
	return SHIM_REAL(csops)(pid, ops, useraddr, usersize);
}
DYLD_INTERPOSE(shim_csops, csops)

// x86Sim: the entitlements installd records for an installed app. The simulator's installd (InstalledContentLibrary's
// MICodeSigningVerifier) reads a bundle's entitlements with _sim_load_entitlements_blob, which takes them only from the
// executable's __TEXT,__entitlements section, where Xcode links a simulator build's entitlements. A device build
// (devapp.rs) and x86Sim's own simulator builds (dev/simsign.rs) carry them in the code signature instead, which the
// process itself sees at run time (Darling's csops falls back to the signature), so installd registered such an app and
// its extensions with containermanagerd without entitlements (no com.apple.MobileContainerManager.Entitlements in its
// code signing info): a lookup of the app groups of that client (cfprefsd's, above) found none. When the section is
// missing (the real function returns -2 and leaves errno alone), the signature's entitlements blob (slot 5, magic
// 0xfade7171: the same header + XML the section path returns) is answered the same way: 0 and the blob when it fits,
// else -1 / ERANGE with its 8-byte header, as the real function answers a short buffer.
extern int _sim_load_entitlements_blob(const char* path, void* buf, size_t size) __attribute__((weak_import));
static int shim_signature_entitlements(const char* path, uint8_t* buf, size_t size)
{
	int fd = open(path, O_RDONLY), r = -2;
	uint32_t h[8], magic;
	uint64_t base = 0;
	uint8_t* cmds = NULL;
	if (fd < 0)
		return -2;
	if (pread(fd, &magic, 4, 0) != 4)
		goto out;
	if (magic == 0xbebafeca) {   // fat (big-endian): the first architecture, as the real function
		if (pread(fd, h, 28, 0) != 28)
			goto out;
		base = OSSwapBigToHostInt32(h[4]);
	}
	if (pread(fd, h, 32, base) != 32 || h[0] != 0xfeedfacf || h[5] > (1 << 20))
		goto out;
	uint32_t ncmds = h[4], sizeofcmds = h[5], csoff = 0, cssize = 0;
	cmds = malloc(sizeofcmds);
	if (!cmds || pread(fd, cmds, sizeofcmds, base + 32) != (ssize_t) sizeofcmds)
		goto out;
	// at <= sizeofcmds throughout (a cmdsize past the end stops the walk), so the subtraction cannot wrap
	for (uint32_t i = 0, at = 0; i < ncmds && sizeofcmds - at >= 16; i++) {
		uint32_t* lc = (uint32_t*) (cmds + at);
		if (lc[0] == 0x1d /* LC_CODE_SIGNATURE */) {
			csoff = lc[2];
			cssize = lc[3];
			break;
		}
		if (lc[1] < 8 || lc[1] > sizeofcmds - at)
			break;
		at += lc[1];
	}
	uint32_t sb[3];
	if (!cssize || pread(fd, sb, 12, base + csoff) != 12 || OSSwapBigToHostInt32(sb[0]) != 0xfade0cc0)
		goto out;
	uint32_t count = OSSwapBigToHostInt32(sb[2]);
	for (uint32_t i = 0; i < count && i < 64; i++) {
		uint32_t ix[2], blob[2];
		if (pread(fd, ix, 8, base + csoff + 12 + 8 * i) != 8)
			goto out;
		if (OSSwapBigToHostInt32(ix[0]) != 5 /* CSSLOT_ENTITLEMENTS */)
			continue;
		uint32_t off = OSSwapBigToHostInt32(ix[1]);
		if (off >= cssize || pread(fd, blob, 8, base + csoff + off) != 8 || OSSwapBigToHostInt32(blob[0]) != 0xfade7171)
			goto out;
		uint32_t len = OSSwapBigToHostInt32(blob[1]);
		if (len <= 8 || len > cssize - off)
			goto out;
		if (size < len) {
			if (size >= 8)
				memcpy(buf, blob, 8);
			errno = ERANGE;
			r = -1;
		} else
			r = pread(fd, buf, len, base + csoff + off) == (ssize_t) len ? 0 : -2;
		break;
	}
out:
	free(cmds);
	close(fd);
	return r;
}
static int shim_sim_load_entitlements_blob(const char* path, void* buf, size_t size)
{
	int r = SHIM_REAL(_sim_load_entitlements_blob)(path, buf, size), e = errno;
	if (r != -2 || !path || !buf)
		return r;
	int s = shim_signature_entitlements(path, buf, size);
	if (s == -2)
		errno = e;
	return s == -2 ? r : s;
}
DYLD_INTERPOSE(shim_sim_load_entitlements_blob, _sim_load_entitlements_blob)

// x86Sim: app group preferences (UserDefaults(suiteName: "group.…"), what an app shares with its widget extension).
// cfprefsd puts a "group." domain in the group's container only for a client that is entitled to the group and is not
// root: CoreFoundation's suite-container lookup (_CFPrefsGetSuiteContainer) asks xpc_connection_get_euid and, for 0,
// logs "Process X running as root is attempting to look up an app group container. That's not supported" and falls
// back to the client's own home. In Apple's simulator every process runs as the Mac user, so that check passes; under
// Darling every process is uid 0, so the app wrote the suite into its own data container and its widget extension
// (another home) never saw it: each read its own copy. In cfprefsd, that one call site (the call to xpc_connection_get_euid
// whose result goes straight to _CFCreateContainerURLForSecurityApplicationIdentifierGroupIdentifierAndUser, found by
// that bl within the next instructions, so any runtime's build) answers 501, the simulator's mobile user, as Apple's
// does; every other euid check of cfprefsd (file permissions, the user a domain belongs to) still sees 0. The lookup
// passes that uid on to its container query (container_query_set_uid), and libsystem_containermanager sends a query
// for another uid to that user's session (xpc_connection_set_target_user_session_uid). There is none here: the
// connection was invalidated at once ("Error getting app group containers for X: XPC_INVALID_REPLY"). In Apple's
// simulator the client's uid is cfprefsd's own, so in cfprefsd the query asks for cfprefsd's own uid (0) here too.
static uintptr_t shim_prefs_group_lookup;   // _CFCreateContainerURLForSecurityApplicationIdentifierGroupIdentifierAndUser
static uintptr_t shim_prefs_group_site;     // the return address of the euid call before it, once seen
static bool shim_prefs_is_group_site(uintptr_t ret)
{
	// cfprefsd asks from many threads at once: the site is published with an atomic store
	if (ret == __atomic_load_n(&shim_prefs_group_site, __ATOMIC_RELAXED))
		return true;
	const uint32_t* code = (const uint32_t*) ret;
	for (int i = 0; i < 8; i++) {
		if ((code[i] & 0xfc000000) != 0x94000000)   // bl imm26
			continue;
		int64_t off = (int64_t) ((int32_t) (code[i] << 6) >> 6) * 4;
		if ((uintptr_t) &code[i] + off != shim_prefs_group_lookup)
			return false;   // the first bl after the call is the lookup, or this is another site
		__atomic_store_n(&shim_prefs_group_site, ret, __ATOMIC_RELAXED);
		shim_log("simshim: cfprefsd app group lookup site\n", 40);
		return true;
	}
	return false;
}
static uid_t shim_xpc_connection_get_euid(xpc_connection_t c)
{
	uid_t u = SHIM_REAL(xpc_connection_get_euid)(c);
	if (u == 0 && shim_prefs_group_lookup && shim_prefs_is_group_site((uintptr_t) __builtin_return_address(0)))
		return 501;
	return u;
}
DYLD_INTERPOSE(shim_xpc_connection_get_euid, xpc_connection_get_euid)
extern void container_query_set_uid(void* query, uid_t uid) __attribute__((weak_import));
static void shim_container_query_set_uid(void* query, uid_t uid)
{
	SHIM_REAL(container_query_set_uid)(query, uid == 501 && shim_prefs_group_lookup ? getuid() : uid);
}
DYLD_INTERPOSE(shim_container_query_set_uid, container_query_set_uid)
__attribute__((constructor)) static void shim_prefs_init(void)
{
	if (strcmp(getprogname(), "cfprefsd"))
		return;
	shim_prefs_group_lookup = (uintptr_t) dlsym(RTLD_DEFAULT, "_CFCreateContainerURLForSecurityApplicationIdentifierGroupIdentifierAndUser");
}

// x86Sim: FileProvider's +[NSURL(FPAdditions) fp_homeDirectory] and +[NSURL(FPAdditions) fp_personaSharedDirectory]
// check `geteuid() == 0` and return nil for root, while the underlying `...ForUserID:` methods ignore the uid on the
// simulator and read SIMULATOR_SHARED_RESOURCES_DIRECTORY. On Apple's simulator every process runs as the Mac user
// (non-zero uid); under Darling every process is uid 0. Without this, ResolverService
// (com.apple.FileProviderResolver.Service) hits "Fatal error: Unable to retrieve home URL" (SIGTRAP) on every
// URLForItemID:reply: call, launchd_sim throttles its respawn by 10 s, and callers such as Settings -> Apps ->
// Safari (DOCDownloadSettings) freeze on the main thread for ~10 s per retry. When geteuid() == 0 and the original
// returns nil, forward to the simulator's mobile user (501).
static id (*shim_fp_home_orig)(id, SEL);
static id (*shim_fp_persona_orig)(id, SEL);
static bool shim_fp_home_done;
static id shim_fp_home(id self, SEL sel)
{
	id r = shim_fp_home_orig(self, sel);
	if (!r && geteuid() == 0) {
		SEL s = sel_registerName("fp_homeDirectoryForUserID:");
		if (class_getClassMethod((Class) self, s))
			return ((id (*)(id, SEL, uid_t)) objc_msgSend)(self, s, (uid_t) 501);
	}
	return r;
}
static id shim_fp_persona(id self, SEL sel)
{
	id r = shim_fp_persona_orig(self, sel);
	if (!r && geteuid() == 0) {
		SEL s = sel_registerName("fp_personaSharedDirectoryPathForUserID:");
		if (class_getClassMethod((Class) self, s)) {
			id path = ((id (*)(id, SEL, uid_t)) objc_msgSend)(self, s, (uid_t) 501);
			if (path)
				return ((id (*)(id, SEL, id, BOOL)) objc_msgSend)(self, sel_registerName("fileURLWithPath:isDirectory:"), path, YES);
		}
	}
	return r;
}
static void shim_fp_home_added(const struct mach_header* mh, intptr_t slide)
{
	(void) mh; (void) slide;
	if (__atomic_load_n(&shim_fp_home_done, __ATOMIC_ACQUIRE))
		return;
	Class c = objc_getClass("NSURL");
	if (!c)
		return;
	Method m1 = class_getClassMethod(c, sel_registerName("fp_homeDirectory"));
	Method m2 = class_getClassMethod(c, sel_registerName("fp_personaSharedDirectory"));
	if (!m1 && !m2)
		return;
	if (__atomic_exchange_n(&shim_fp_home_done, true, __ATOMIC_ACQ_REL))
		return;
	if (m1) {
		shim_fp_home_orig = (id (*)(id, SEL)) method_getImplementation(m1);
		method_setImplementation(m1, (IMP) shim_fp_home);
	}
	if (m2) {
		shim_fp_persona_orig = (id (*)(id, SEL)) method_getImplementation(m2);
		method_setImplementation(m2, (IMP) shim_fp_persona);
	}
}
__attribute__((constructor)) static void shim_fp_home_init(void)
{
	_dyld_register_func_for_add_image(shim_fp_home_added);
}

// Diagnostics: print every Objective-C exception's name and reason to stderr (os_log may be
// off), then throw it as usual
extern void objc_exception_throw(id exception) __attribute__((noreturn));
static void shim_print_cfstring(const char* label, CFStringRef s)
{
	char buf[1024] = "(null)";
	if (s)
		CFStringGetCString(s, buf, sizeof(buf), kCFStringEncodingUTF8);
	char line[1200];
	int n = snprintf(line, sizeof(line), "simshim: exception %s: %s\n", label, buf);
	shim_log(line, n);
}
static void shim_objc_exception_throw(id exception) __attribute__((noreturn));
static void shim_objc_exception_throw(id exception)
{
	// any object can be thrown (CIBarcode throws an NSError and catches it itself): ask only what it answers, else
	// the hook's own "unrecognized selector" exception escapes the thrower's @catch and kills the app
	CFStringRef (*msg)(id, SEL) = (CFStringRef (*)(id, SEL)) objc_msgSend;
	SEL nameSel = sel_registerName("name"), reasonSel = sel_registerName("reason");
	Class cls = exception ? object_getClass(exception) : NULL;
	if (cls && class_respondsToSelector(cls, nameSel) && class_respondsToSelector(cls, reasonSel))
	{
		shim_print_cfstring("name", msg(exception, nameSel));
		shim_print_cfstring("reason", msg(exception, reasonSel));
	}
	else
	{
		char line[256];
		int n = snprintf(line, sizeof(line), "simshim: exception object of class %s\n", cls ? class_getName(cls) : "nil");
		shim_log(line, n);
	}
	void* frames[48];
	int n = backtrace(frames, 48);
	for (int i = 0; i < n; i++)
	{
		Dl_info info;
		char line[512];
		int len;
		if (dladdr(frames[i], &info) && info.dli_fname)
			len = snprintf(line, sizeof(line), "simshim:   %p %s+%#lx (%s+%#lx)\n", frames[i], strrchr(info.dli_fname, '/') ? strrchr(info.dli_fname, '/') + 1 : info.dli_fname,
				(unsigned long) ((char*) frames[i] - (char*) info.dli_fbase), info.dli_sname ? info.dli_sname : "?", info.dli_saddr ? (unsigned long) ((char*) frames[i] - (char*) info.dli_saddr) : 0);
		else
			len = snprintf(line, sizeof(line), "simshim:   %p\n", frames[i]);
		shim_log(line, len);
	}
	SHIM_REAL(objc_exception_throw)(exception);
	__builtin_unreachable();
}
DYLD_INTERPOSE(shim_objc_exception_throw, objc_exception_throw)

// With os_log disabled (OS_ACTIVITY_MODE=disable, there is no logd), os_state_add_handler
// returns 0 and BaseBoard's BSLogAddStateCaptureBlockWithTitle returns nil, which SpringBoard
// adds to a set (PaperBoardUI) and crashes. Hand out dummy handles instead.
typedef uint64_t os_state_handle_t;
extern os_state_handle_t os_state_add_handler(dispatch_queue_t queue, void* block);
extern void os_state_remove_handler(os_state_handle_t handle);
#define SHIM_STATE_HANDLE_BASE 0x7a000000ULL
// x86Sim (Speed 24, diagnostics): X86SIM_STATEDUMP=<dir> in a job's environment (X86SIM_JOBENV) keeps its
// state-capture handlers (what sysdiagnose collects: RunningBoard's assertions and process states, ...); creating
// <dir>/req runs them all (every 5 s while it exists) and writes each one's title and data (a binary plist holding a
// description string; `strings` reads it) to <dir>/<pid>.<n>. <dir> must not be in the prefix overlay (the guest
// caches the miss): use a guest path into the device data, e.g. /Volumes/SystemRoot<data>/tmp/x86sim-state.
struct shim_state_hints { uint32_t version; const char* requestor; uint32_t api; uint32_t reason; };
struct shim_state_data { uint32_t type; uint32_t size; char decoder[96]; char title[64]; uint8_t data[]; };
typedef struct shim_state_data* (^shim_state_block)(struct shim_state_hints*);
static struct { dispatch_queue_t q; shim_state_block b; } shim_state[64];
static int shim_nstate;
static void shim_state_run(void* ctx)
{
	char req[512];
	snprintf(req, sizeof req, "%s/req", (const char*) ctx);
	if (access(req, F_OK))
		return;
	for (int i = 0; i < shim_nstate; i++)
		dispatch_async(shim_state[i].q ? shim_state[i].q : dispatch_get_global_queue(0, 0), ^{
			struct shim_state_hints h = { 1, "x86sim", 1, 1 };
			struct shim_state_data* d = shim_state[i].b(&h);
			if (!d)
				return;
			char p[512];
			snprintf(p, sizeof p, "%s/%d.%d", (const char*) ctx, getpid(), i);
			int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
			if (fd >= 0) { dprintf(fd, "%.64s\n", d->title); write(fd, d->data, d->size); close(fd); }
			free(d);
		});
}
static void shim_state_keep(dispatch_queue_t queue, void* block)
{
	static dispatch_source_t timer;
	const char* dir = getenv("X86SIM_STATEDUMP");
	if (!dir || shim_nstate >= 64)
		return;
	shim_state[shim_nstate].q = queue;
	shim_state[shim_nstate].b = Block_copy((shim_state_block) block);
	shim_nstate++;
	if (!timer) {
		timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_global_queue(0, 0));
		dispatch_set_context(timer, strdup(dir));
		dispatch_source_set_event_handler_f(timer, shim_state_run);
		dispatch_source_set_timer(timer, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC), 5 * NSEC_PER_SEC, NSEC_PER_SEC);
		dispatch_resume(timer);
	}
}
static os_state_handle_t shim_os_state_add_handler(dispatch_queue_t queue, void* block)
{
	static uint64_t next = SHIM_STATE_HANDLE_BASE;
	os_state_handle_t h = SHIM_REAL(os_state_add_handler)(queue, block);
	shim_state_keep(queue, block);
	return h ? h : __atomic_add_fetch(&next, 1, __ATOMIC_RELAXED);
}
DYLD_INTERPOSE(shim_os_state_add_handler, os_state_add_handler)
static void shim_os_state_remove_handler(os_state_handle_t handle)
{
	if (handle <= SHIM_STATE_HANDLE_BASE || handle > SHIM_STATE_HANDLE_BASE + 0x1000000)
		SHIM_REAL(os_state_remove_handler)(handle);
}
DYLD_INTERPOSE(shim_os_state_remove_handler, os_state_remove_handler)

// x86Sim: with os_log disabled here (OS_ACTIVITY_MODE=disable, shim_quiet_os_log below) os_signpost_id_generate returns
// OS_SIGNPOST_ID_NULL, where Apple's simulator (signposts on) gives an id. Code keys work on that id, not only signposts:
// SpringBoard's _createProcessExecutionContextFromContext:entity: takes an app launch's signpost id from
// libapp_launch_measurement's alm_app_will_launch_with_details_and_metrics_payload (os_signpost_id_generate on
// com.apple.FrontBoard/AppLaunch) and hands it to the app in its UIApplicationSceneTransitionContext (signpostID);
// the app's UIKit passes it to alm_app_did_present_with_metrics_payload, which records the launch only for a non-zero
// id. With 0 the launch was never recorded, and MetricKit's finishExtendedLaunchMeasurement failed MXErrorDomain 5
// (alm 6, no launch measured) where Apple's answers 4 (unknown task; sdkcov func:MetricKit). Give an id the way
// libtrace does when signposts are on (a process-wide counter); emitting with it stays a no-op while os_log is off.
// (With OS_ACTIVITY_MODE=disable os_log_create itself hands out OS_LOG_DISABLED, so that log gets ids too.)
typedef uint64_t shim_signpost_id_t;
extern shim_signpost_id_t os_signpost_id_generate(void* log);
static shim_signpost_id_t shim_os_signpost_id_generate(void* log)
{
	static shim_signpost_id_t next;
	shim_signpost_id_t id = SHIM_REAL(os_signpost_id_generate)(log);
	if (id)
		return id;
	const char* m = getenv("OS_ACTIVITY_MODE");
	if (!m || strcmp(m, "disable"))
		return id;
	return __atomic_add_fetch(&next, 1, __ATOMIC_RELAXED);
}
DYLD_INTERPOSE(shim_os_signpost_id_generate, os_signpost_id_generate)

// BaseBoard's BSPathExistsOnSystemPartition(path): [path stringByStandardizingPath] hasPrefix BSSystemRootDirectory()
// (IPHONE_SIMULATOR_ROOT). On a Mac the runtime is a cryptex mounted under /private/var/run/com.apple.security.cryptexd/
// mnt/..., and standardizing drops the /private, so no path is ever "on the system partition" in Apple's simulator.
// Here the root has no /private and every runtime binary was: FrontBoard's FBServiceClientAuthenticator then let any
// system daemon through its "system partition" credential (e.g. SpringBoard's CFUserNotification server took
// mobiletimerd's AlarmKit prompt that Apple's refuses, FBServiceClientAuthenticatorErrorDomain 13). Answer as Apple's.
// (BaseBoard is referenced weakly and looked up at run time: -Wl,-U in mac-build-arm64-shims.sh.)
extern bool BSPathExistsOnSystemPartition(const void* path) __attribute__((weak_import));
static bool shim_BSPathExistsOnSystemPartition(const void* path) { (void) path; return false; }
DYLD_INTERPOSE(shim_BSPathExistsOnSystemPartition, BSPathExistsOnSystemPartition)

// Diagnostics: log failing sqlite3_open_v2 calls (path, result, message, errno)
static int shim_sqlite3_open_v2(const char* filename, sqlite3** db, int flags, const char* vfs)
{
	int rc = SHIM_REAL(sqlite3_open_v2)(filename, db, flags, vfs);
	if (rc != SQLITE_OK)
	{
		char line[1200];
		int n = snprintf(line, sizeof(line), "simshim: sqlite3_open_v2(%s, flags %#x, vfs %s) -> %d %s errno %d\n",
			filename, flags, vfs ? vfs : "-", rc, db && *db ? sqlite3_errmsg(*db) : "?", db && *db ? sqlite3_system_errno(*db) : 0);
		shim_log(line, n);
	}
	return rc;
}
DYLD_INTERPOSE(shim_sqlite3_open_v2, sqlite3_open_v2)

// Sandbox extensions: the simulator's libsystem_sandbox issues them through __mac_syscall("Sandbox"), which
// Darling does not implement (ENOSYS), and nothing is sandboxed here anyway. Issue opaque tokens and accept any
// token. Without them PosterBoard could not hand poster paths to its extensions ("cannot extend access ...
// sandbox errno=78") and drew no wallpaper.
extern char* sandbox_extension_issue_file(const char*, const char*, uint32_t);
extern char* sandbox_extension_issue_file_to_process(const char*, const char*, uint32_t, audit_token_t);
extern char* sandbox_extension_issue_file_to_process_by_pid(const char*, const char*, uint32_t, pid_t);
extern char* sandbox_extension_issue_file_to_self(const char*, const char*, uint32_t);
extern char* sandbox_extension_issue_generic(const char*, uint32_t);
extern char* sandbox_extension_issue_generic_to_process(const char*, uint32_t, audit_token_t);
extern char* sandbox_extension_issue_generic_to_process_by_pid(const char*, uint32_t, pid_t);
extern char* sandbox_extension_issue_mach(const char*, const char*, uint32_t);
extern char* sandbox_extension_issue_mach_to_process(const char*, const char*, uint32_t, audit_token_t);
extern char* sandbox_extension_issue_mach_to_process_by_pid(const char*, const char*, uint32_t, pid_t);
extern char* sandbox_extension_issue_iokit_registry_entry_class(const char*, const char*, uint32_t);
extern char* sandbox_extension_issue_iokit_registry_entry_class_to_process(const char*, const char*, uint32_t, audit_token_t);
extern char* sandbox_extension_issue_iokit_registry_entry_class_to_process_by_pid(const char*, const char*, uint32_t, pid_t);
extern int64_t sandbox_extension_consume(const char*);
extern int sandbox_extension_release(int64_t);
static char* fake_token(const char* cls, const char* what)
{
	char buf[1200];
	snprintf(buf, sizeof(buf), "x86sim-sandbox-extension;%s;%s", cls ? cls : "", what ? what : "");
	return strdup(buf);
}
#define SB_FILE(name, ...) static char* shim_##name(const char* cls, const char* path, uint32_t flags, ##__VA_ARGS__) { return fake_token(cls, path); } DYLD_INTERPOSE(shim_##name, name)
#define SB_GEN(name, ...) static char* shim_##name(const char* cls, uint32_t flags, ##__VA_ARGS__) { return fake_token(cls, NULL); } DYLD_INTERPOSE(shim_##name, name)
SB_FILE(sandbox_extension_issue_file)
SB_FILE(sandbox_extension_issue_file_to_process, audit_token_t t)
SB_FILE(sandbox_extension_issue_file_to_process_by_pid, pid_t p)
SB_FILE(sandbox_extension_issue_file_to_self)
SB_GEN(sandbox_extension_issue_generic)
SB_GEN(sandbox_extension_issue_generic_to_process, audit_token_t t)
SB_GEN(sandbox_extension_issue_generic_to_process_by_pid, pid_t p)
SB_FILE(sandbox_extension_issue_mach)
SB_FILE(sandbox_extension_issue_mach_to_process, audit_token_t t)
SB_FILE(sandbox_extension_issue_mach_to_process_by_pid, pid_t p)
SB_FILE(sandbox_extension_issue_iokit_registry_entry_class)
SB_FILE(sandbox_extension_issue_iokit_registry_entry_class_to_process, audit_token_t t)
SB_FILE(sandbox_extension_issue_iokit_registry_entry_class_to_process_by_pid, pid_t p)
static int64_t shim_sandbox_extension_consume(const char* token)
{
	if (!token) { errno = EINVAL; return -1; }
	static int64_t next = 1;
	return __atomic_fetch_add(&next, 1, __ATOMIC_RELAXED);
}
DYLD_INTERPOSE(shim_sandbox_extension_consume, sandbox_extension_consume)
static int shim_sandbox_extension_release(int64_t handle) { return 0; }
DYLD_INTERPOSE(shim_sandbox_extension_release, sandbox_extension_release)

// x86Sim: no Metal here. IconFoundation's -[IFConcreteImage ICRIconLayer] (and CALayer, which calls it) builds the icon layer natively
// (ICRIconLayer: needs an RBDevice, i.e. Metal, and the image's layer data, which iconservicesagent cannot
// produce with its software renderer: "layer data size zero", TextureIOError.usingSoftwareRenderer), else nil.
// SpringBoard's home screen asks for native layers only (SBHGetIconLayerFromIconServicesImage without the
// CGImage-fallback option), so every icon loaded asynchronously after a cache miss stayed a gray placeholder
// (only icons served synchronously from a warm cache, which go the UIImage path, had colour). Fall back to a
// plain CALayer with the flat CGImage as contents, as SBHGetIconLayerFromIconServicesImage itself does with
// that option.
static IMP shim_ifimage_calayer_orig;
static id shim_ifimage_calayer(id self, SEL sel)
{
	id layer = ((id (*)(id, SEL)) shim_ifimage_calayer_orig)(self, sel);
	static int n;
	if (n++ < 3) { char b[160]; int k = snprintf(b, sizeof b, "simshim: IFConcreteImage ICRIconLayer -> %p\n", (void*) layer); shim_log(b, k); }
	if (layer)
		return layer;
	void* image = ((void* (*)(id, SEL)) objc_msgSend)(self, sel_registerName("CGImage"));
	Class ca = objc_getClass("CALayer");
	if (!image || !ca)
		return nil;
	// off the main thread CA aborts on an implicit transaction: use an explicit background one, as
	// SBHGetIconLayerFromIconServicesImage does
	Class tx = objc_getClass("CATransaction");
	bool bg = !pthread_main_np() && tx;
	if (bg) {
		((void (*)(Class, SEL)) objc_msgSend)(tx, sel_registerName("begin"));
		if (class_respondsToSelector(object_getClass((id) tx), sel_registerName("activateBackground:")))
			((void (*)(Class, SEL, BOOL)) objc_msgSend)(tx, sel_registerName("activateBackground:"), YES);
	}
	layer = ((id (*)(Class, SEL)) objc_msgSend)(ca, sel_registerName("layer"));
	((void (*)(id, SEL, id)) objc_msgSend)(layer, sel_registerName("setContents:"), (id) image);
	double scale = ((double (*)(id, SEL)) objc_msgSend)(self, sel_registerName("scale"));
	if (scale > 0)
		((void (*)(id, SEL, double)) objc_msgSend)(layer, sel_registerName("setContentsScale:"), scale);
	if (bg)
		((void (*)(Class, SEL)) objc_msgSend)(tx, sel_registerName("commit"));
	return layer;
}
static void shim_ifimage_added(const struct mach_header* mh, intptr_t slide)
{
	if (shim_ifimage_calayer_orig)
		return;
	Class c = objc_getClass("IFConcreteImage");
	Method m = c ? class_getInstanceMethod(c, sel_registerName("ICRIconLayer")) : NULL;
	if (!m)
		return;
	shim_ifimage_calayer_orig = method_setImplementation(m, (IMP) shim_ifimage_calayer);
	shim_log("simshim: hooked IFConcreteImage ICRIconLayer\n", 45);
}
__attribute__((constructor)) static void shim_ifimage_init(void)
{
	_dyld_register_func_for_add_image(shim_ifimage_added);
}

// x86Sim: watchOS face snapshots. At every boot ClockFace has nanotimekitd's NTKFaceSnapshotService render the face
// gallery (~150 faces and variants; nothing is persisted across boots on this platform). Most gallery faces carry
// complications of apps the watchOS simulator runtime ships only as localization stubs (no executable: Heart Rate,
// Activity, World Clock, Timer, Mind, Weather), so chronod has no extension for them, the widget scene never gets live
// content, and each such complication waits out its content confirmation: 5 s (ensureContentWithTimeout:) + 10 s
// (prepareForSnapshotWithTimeout:, +[NTKWidgetRichComplicationView _widgetSnapshotTimeout]) per face, then renders
// empty anyway. The pass took ~37 min, and all that time the service stayed dirty (an XPC transaction) at 35-260 MB
// PSS (each render faults ~150-200 MB of dyld cache / AOT image back in), and relaunched at once when reclaimed.
// For a widget whose extension the host's CHSWidgetExtensionProvider does not know, the same calls run with a 50 ms
// timeout: the same empty complication, ~0.2-0.5 s per face, the pass is done in ~2-3 min and the idle service exits.
// Widgets of installed extensions keep their timeouts. X86SIM_CHUIS_FAST=0: off.
#if TARGET_OS_WATCH
static void (*shim_chuis_ensure_orig)(id, SEL, double, void*);
static void (*shim_chuis_snap_orig)(id, SEL, double, id, void*);
static void (*shim_chuis_prep_orig)(id, SEL, double, void*);
static Ivar shim_chuis_prov, shim_chuis_widget;
static double shim_chuis_timeout(id self, double t)
{
	id prov = shim_chuis_prov ? object_getIvar(self, shim_chuis_prov) : nil;
	id w = shim_chuis_widget ? object_getIvar(self, shim_chuis_widget) : nil;
	id ident = w ? ((id (*)(id, SEL)) objc_msgSend)(w, sel_registerName("extensionIdentity")) : nil;
	if (!prov || !ident || t <= 0.05)
		return t;
	id ext = ((id (*)(id, SEL, id)) objc_msgSend)(prov, sel_registerName("widgetExtensionForExtensionIdentity:"), ident);
	return ext ? t : 0.05;
}
static void shim_chuis_ensure(id self, SEL sel, double t, void* completion)
{
	shim_chuis_ensure_orig(self, sel, shim_chuis_timeout(self, t), completion);
}
static void shim_chuis_snap(id self, SEL sel, double t, id queue, void* completion)
{
	shim_chuis_snap_orig(self, sel, shim_chuis_timeout(self, t), queue, completion);
}
static void shim_chuis_prep(id self, SEL sel, double t, void* completion)
{
	shim_chuis_prep_orig(self, sel, shim_chuis_timeout(self, t), completion);
}
static void shim_chuis_added(const struct mach_header* mh, intptr_t slide)
{
	static bool done;
	Class h = objc_getClass("CHUISWidgetHostViewController"), wh = objc_getClass("CHUISWatchComplicationsWidgetHostViewController");
	if (done || !h || !wh)
		return;
	done = true;
	shim_chuis_prov = class_getInstanceVariable(h, "_extensionProvider");
	shim_chuis_widget = class_getInstanceVariable(h, "_widget");
	if (!shim_chuis_prov || !shim_chuis_widget)
		return;
	Method m;
	if ((m = class_getInstanceMethod(h, sel_registerName("ensureContentWithTimeout:completion:"))))
		shim_chuis_ensure_orig = (void*) method_setImplementation(m, (IMP) shim_chuis_ensure);
	if ((m = class_getInstanceMethod(h, sel_registerName("snapshotContentWithTimeout:queue:completion:"))))
		shim_chuis_snap_orig = (void*) method_setImplementation(m, (IMP) shim_chuis_snap);
	if ((m = class_getInstanceMethod(wh, sel_registerName("prepareForSnapshotWithTimeout:completion:"))))
		shim_chuis_prep_orig = (void*) method_setImplementation(m, (IMP) shim_chuis_prep);
}
__attribute__((constructor)) static void shim_chuis_init(void)
{
	const char* e = getenv("X86SIM_CHUIS_FAST");
	if (!(e && *e == '0'))
		_dyld_register_func_for_add_image(shim_chuis_added);
}
#endif

// x86Sim Platforms 1: tvOS system sleep. PineBoard's sleep (power button held, Settings > Sleep Now, the idle timer) runs
// -[PBPowerManager sleepSystemWithReason:completion:]: its own will-sleep step sends HDMI-CEC standby through
// +[PBExternalControlSystem sendAction:withCompletion:] and then cycles the display mode for sleep, and neither ever
// answers here (no HDMI sink, no CEC). The power state stayed "going down to sleep" (2), PineBoard's hot-black window
// covered the screen, and every wake was refused ("Unable to wake device for launch ... (wake failed)", power manager
// error 8001): a black TV until the device was restarted. The simulator has no TV to put in standby: the request
// completes at once as declined (NO, nil) and the system stays awake. X86SIM_TV_SLEEP=1 keeps PineBoard's own.
static void shim_pb_sleep(id self, SEL sel, unsigned long reason, void (^completion)(BOOL, id))
{
	(void) self; (void) sel;
	char b[120];
	int k = snprintf(b, sizeof b, "simshim: PineBoard sleep request (reason %lu) declined: no TV to put in standby\n", reason);
	shim_log(b, k);
	if (completion)
		completion(NO, nil);
}
static void shim_pb_added(const struct mach_header* mh, intptr_t slide)
{
	static bool done;
	if (done)
		return;
	Class c = objc_getClass("PBPowerManager");
	Method m = c ? class_getInstanceMethod(c, sel_registerName("sleepSystemWithReason:completion:")) : NULL;
	if (!m)
		return;
	done = true;
	method_setImplementation(m, (IMP) shim_pb_sleep);
	shim_log("simshim: hooked PBPowerManager sleepSystemWithReason:completion:\n", 65);
}
// x86Sim Platforms 2 (visionOS): wakeboardd (the compositor) opens the named semaphore "wakeboardd.first-boot" and,
// when it has no count (the first wakeboardd since the device booted), keeps the display "pulsing until system shell
// (backboardd) comes up". Here that never ended: its real-time render loop never started, so backboardd's compositor
// layer timed out every 10 s (com.apple.compositor.layer -1000) and nothing was ever drawn. The semaphore is given its
// count before wakeboardd looks, as on its later starts. X86SIM_XR_PULSE=1 keeps the first-boot pulse.
// DEBUG (Platforms 2): log compositor-layer errors with their userInfo (the underlying error a -1000 wraps)
static id (*orig_err)(id, SEL, id, long, id);
static id dbg_err(id cls, SEL sel, id domain, long code, id info)
{
	if (code == -1000 && info) {
		id d = ((id (*)(id, SEL))objc_msgSend)(info, sel_registerName("description"));
		const char* c = d ? ((const char* (*)(id, SEL))objc_msgSend)(d, sel_registerName("UTF8String")) : "?";
		shim_logf("simshim: -1000 userInfo: %s\n", c);
	}
	return orig_err(cls, sel, domain, code, info);
}

static id (*orig_nst)(id, SEL, id);
static id dbg_nst(id self, SEL sel, id desc)
{
	id r = orig_nst(self, sel, desc);
	shim_logf("simshim: MTLSimDevice newSharedTextureWithDescriptor -> %p\n", (void*)r);
	return r;
}
static id (*orig_tinit)(id, SEL, id, unsigned long, void*, unsigned long, void*, id, id, BOOL);
static id dbg_tinit(id self, SEL sel, id desc, unsigned long fmt, void* surf, unsigned long plane, void* ref, id heap, id dev, BOOL shareable)
{
	id r = orig_tinit(self, sel, desc, fmt, surf, plane, ref, heap, dev, shareable);
	shim_logf("simshim: MTLSimTexture init iosurface %p plane %lu ref %p shareable %d -> %p\n", surf, plane, ref, shareable, (void*)r);
	return r;
}
static void dbg_add_image(const struct mach_header* mh, intptr_t slide)
{
	(void)mh; (void)slide;
	static int done;
	Class d = objc_getClass("MTLSimDevice"), t = objc_getClass("MTLSimTexture");
	if (done || !d || !t) return;
	done = 1;
	Method m = class_getInstanceMethod(d, sel_registerName("newSharedTextureWithDescriptor:"));
	if (m) orig_nst = (void*)method_setImplementation(m, (IMP)dbg_nst);
	m = class_getInstanceMethod(t, sel_registerName("initWithDescriptor:decompressedPixelFormat:iosurface:plane:textureRef:heap:device:shareable:"));
	if (m) orig_tinit = (void*)method_setImplementation(m, (IMP)dbg_tinit);
	shim_logf("simshim: MTLSimDriver debug hooks %p %p\n", (void*)orig_nst, (void*)orig_tinit);
}

// Platforms 2 debug (X86SIM_XR_EVLOG=1): shared event handles as they cross processes
static id (*ev_initcoder_orig)(id, SEL, id);
static id (*ev_open_orig)(id, SEL, id);
static id (*ev_newhandle_orig)(id, SEL);
static uint32_t ev_port(id h) { return h ? ((uint32_t (*)(id, SEL)) objc_msgSend)(h, sel_registerName("eventPort")) : 0; }
static id ev_initcoder(id self, SEL sel, id coder)
{
	id r = ev_initcoder_orig(self, sel, coder);
	shim_logf("simshim: event handle decoded: port %#x (%p)\n", ev_port(r), (void*) r);
	return r;
}
static id ev_open(id self, SEL sel, id h)
{
	id r = ev_open_orig(self, sel, h);
	shim_logf("simshim: newSharedEventWithHandle %p port %#x -> %p\n", (void*) h, ev_port(h), (void*) r);
	if (!h) {
		id st = ((id (*)(id, SEL)) objc_msgSend)((id) objc_getClass("NSThread"), sel_registerName("callStackSymbols"));
		id d = ((id (*)(id, SEL)) objc_msgSend)(st, sel_registerName("description"));
		shim_logf("%s\n", ((const char* (*)(id, SEL)) objc_msgSend)(d, sel_registerName("UTF8String")));
	}
	return r;
}
static id ev_newhandle(id self, SEL sel)
{
	id r = ev_newhandle_orig(self, sel);
	shim_logf("simshim: event %p newSharedEventHandle -> %p port %#x\n", (void*) self, (void*) r, ev_port(r));
	return r;
}
static void ev_added(const struct mach_header* mh, intptr_t slide)
{
	(void) mh; (void) slide;
	static bool h1, h2, h3;
	Class hc = objc_getClass("MTLSharedEventHandle"), dc = objc_getClass("MTLSimDevice"), ec = objc_getClass("MTLSimSharedEvent");
	Method m;
	if (!h1 && hc && (m = class_getInstanceMethod(hc, sel_registerName("initWithCoder:")))) { h1 = true; ev_initcoder_orig = (void*) method_setImplementation(m, (IMP) ev_initcoder); }
	if (!h2 && dc && (m = class_getInstanceMethod(dc, sel_registerName("newSharedEventWithHandle:")))) { h2 = true; ev_open_orig = (void*) method_setImplementation(m, (IMP) ev_open); }
	if (!h3 && ec && (m = class_getInstanceMethod(ec, sel_registerName("newSharedEventHandle")))) { h3 = true; ev_newhandle_orig = (void*) method_setImplementation(m, (IMP) ev_newhandle); }
}
__attribute__((constructor)) static void shim_ev_init(void)
{
	if (getenv("X86SIM_XR_EVLOG")) _dyld_register_func_for_add_image(ev_added);
}

// x86Sim: Metal libraries built for a device. x86Sim runs device builds (.ipa, .xcarchive, a device .app): their
// precompiled metallibs (Rive's in Duolingo, Unity's, an app's default.metallib) hold AIR with a device triple
// (air64-apple-ios<version>). The simulator runtime's compiler takes only a "-simulator" triple:
// MTLCompilerObject::readModuleFromBinaryRequest (MTLCompiler.framework) fails every function of such a library with
// "Target OS is incompatible: library was not compiled for the simulator", so the app's pipelines are never made and
// what they draw stays empty. On Apple's simulator the app would have been rebuilt for the simulator target, which
// changes the triple and nothing else in the AIR. The same compiler function first applies the library's override
// triple (-[_MTLLibrary setOverrideTriple:], MTLLibraryData's overrideTriple), so a library whose metallib header does
// not say it was built for a simulator gets this platform's simulator triple, the version taken from the header (older
// metallibs, format 2.4 and before, record no target: the platform's minimum is used). A library the app gave an
// override triple itself, and libraries already built for a simulator, are left as they are.
// X86SIM_METAL_RETARGET=0: off. X86SIM_METAL_RETARGET=log: also log every library it looks at.
#if TARGET_OS_TV
#define SHIM_AIR_OS "tvos"
#define SHIM_AIR_MIN "13.0.0"
#elif TARGET_OS_WATCH
#define SHIM_AIR_OS "watchos"
#define SHIM_AIR_MIN "6.0.0"
#elif TARGET_OS_VISION
#define SHIM_AIR_OS "xros"
#define SHIM_AIR_MIN "1.0.0"
#else
#define SHIM_AIR_OS "ios"
#define SHIM_AIR_MIN "13.0.0"
#endif
// visionOS device builds record their own target (0x8b), past the range of the other device platforms
#if TARGET_OS_VISION
#define SHIM_AIR_XROS_DEVICE(os) ((os) == 0x8b)
#else
#define SHIM_AIR_XROS_DEVICE(os) false
#endif
static id (*shim_mtllib_init_orig)(id, SEL, void*, id);
static int shim_mtllib_log;
// The metallib header's target OS byte (offset 11): 0 = not recorded, else 0x80 | the LC_BUILD_VERSION platform:
// 0x81-0x86 = macOS, iOS, tvOS, watchOS, bridgeOS, Mac Catalyst; 0x87-0x89 = the iOS, tvOS and watchOS simulators;
// 0x8b / 0x8c = visionOS and its simulator (taken as a device target only in visionOS's build). Returns false when the
// library needs no override (a simulator target, or a header this does not know).
static bool shim_mtllib_triple(id lib, char* out, size_t n, unsigned* target)
{
	*target = 0xff;
	id data = class_respondsToSelector(object_getClass(lib), sel_registerName("libraryDataContents"))
		? ((id (*)(id, SEL)) objc_msgSend)(lib, sel_registerName("libraryDataContents")) : nil;
	if (!data)
		return false;
	const uint8_t* h = NULL;
	size_t len = 0;
	dispatch_data_t map = NULL;
	if (class_respondsToSelector(object_getClass(data), sel_registerName("bytes"))) {
		h = ((const void* (*)(id, SEL)) objc_msgSend)(data, sel_registerName("bytes"));
		len = ((size_t (*)(id, SEL)) objc_msgSend)(data, sel_registerName("length"));
	} else {
		const void* p = NULL;
		map = dispatch_data_create_map((dispatch_data_t) data, &p, &len);
		h = p;
	}
	bool ok = false;
	if (h && len >= 16 && memcmp(h, "MTLB", 4) == 0) {
		unsigned os = h[11], major = h[12] | h[13] << 8, minor = h[14] | h[15] << 8;
		*target = os;
		if (os == 0 || (os >= 0x81 && os <= 0x86) || SHIM_AIR_XROS_DEVICE(os)) {
			if (os == 0 || major == 0)
				snprintf(out, n, "air64-apple-" SHIM_AIR_OS SHIM_AIR_MIN "-simulator");
			else
				snprintf(out, n, "air64-apple-" SHIM_AIR_OS "%u.%u.0-simulator", major, minor);
			ok = true;
		}
	}
	if (map)
		dispatch_release(map);
	return ok;
}
static id shim_mtllib_init(id self, SEL sel, void* container, id device)
{
	self = shim_mtllib_init_orig(self, sel, container, device);
	if (!self)
		return self;
	SEL ot = sel_registerName("overrideTriple");
	if (((id (*)(id, SEL)) objc_msgSend)(self, ot))
		return self;  // the app chose one
	if (class_respondsToSelector(object_getClass(self), sel_registerName("isStub"))
		&& ((BOOL (*)(id, SEL)) objc_msgSend)(self, sel_registerName("isStub")))
		return self;
	char triple[96];
	unsigned target;
	if (!shim_mtllib_triple(self, triple, sizeof triple, &target)) {
		if (shim_mtllib_log)
			shim_logf("simshim: Metal library %p: target %#x, left as it is\n", (void*) self, target);
		return self;
	}
	id s = ((id (*)(Class, SEL, const char*)) objc_msgSend)(objc_getClass("NSString"), sel_registerName("stringWithUTF8String:"), triple);
	((void (*)(id, SEL, id)) objc_msgSend)(self, sel_registerName("setOverrideTriple:"), s);
	static int n;
	if (shim_mtllib_log || n++ < 3)
		shim_logf("simshim: Metal library %p built for a device (target %#x): override triple %s\n", (void*) self, target, triple);
	return self;
}
// The Metal hooks go in once their class is there: from dyld's add-image callback, or after a dlopen (shim_metal_dlopen).
// Installed at most once (a second method_setImplementation would make the hook call itself): the flag is taken
// atomically, as a dlopen on another thread can race the callback.
static bool shim_mtllib_on, shim_mtllib_done;
static void shim_mtllib_added(const struct mach_header* mh, intptr_t slide)
{
	(void) mh; (void) slide;
	if (__atomic_load_n(&shim_mtllib_done, __ATOMIC_ACQUIRE))
		return;
	Class c = objc_getClass("_MTLLibrary");
	Method m = c ? class_getInstanceMethod(c, sel_registerName("initWithLibraryContainer:device:")) : NULL;
	if (!m || !class_getInstanceMethod(c, sel_registerName("setOverrideTriple:")))
		return;
	if (__atomic_exchange_n(&shim_mtllib_done, true, __ATOMIC_ACQ_REL))
		return;
	// the original first: once the hook is visible another thread may call it
	shim_mtllib_init_orig = (void*) method_getImplementation(m);
	method_setImplementation(m, (IMP) shim_mtllib_init);
}
__attribute__((constructor)) static void shim_mtllib_setup(void)
{
	const char* e = getenv("X86SIM_METAL_RETARGET");
	if (e && strcmp(e, "0") == 0)
		return;
	shim_mtllib_log = e && strcmp(e, "log") == 0;
	shim_mtllib_on = true;
	_dyld_register_func_for_add_image(shim_mtllib_added);
}

// x86Sim: colour attachments read in fragment shaders (framebuffer fetch) in device builds. Every iPhone GPU can read
// the render target, so a device build may do it without asking (Rive's renderer in a device build always does).
// The simulator runtime's compiler refuses such a function: MTLCompilerObject::runFragmentPasses passes a flag from
// the request (bit 29 of its header's word 1) to MTLCheckPixelFormatValidPass::checkPixelFormatValid, and without it
// formatIsValid fails an [[color(n)]] input with "reading from a rendertarget is not supported", so the pipeline is
// never made. x86Sim's GPU stand-in can read them: metal2vulkan takes the colour attachments' formats from the
// pipeline and reads them as input attachments (docs/METAL.md, "Render path"). In MTLCompiler that flag's load,
// ubfx w4, w8, #29, #1 between ldr w8, [x8, #4] and ldr x1, [x1, #0x30] (one place in iOS 27.2's), becomes
// mov w4, #1: the check of the formats themselves still runs. A compiler without that sequence is left unpatched.
// X86SIM_METAL_FBFETCH=0: off.
static void shim_mtlc_added(const struct mach_header* mh, intptr_t slide)
{
	(void) slide;
	static bool done;
	if (done)
		return;
	Dl_info info;
	if (!dladdr(mh, &info) || !info.dli_fname)
		return;
	const char* suffix = "/MTLCompiler.framework/MTLCompiler";
	size_t nl = strlen(info.dli_fname), sl = strlen(suffix);
	if (nl < sl || strcmp(info.dli_fname + nl - sl, suffix))
		return;
	done = true;
	unsigned long size = 0;
	uint32_t* text = (uint32_t*) getsectiondata((const struct mach_header_64*) mh, "__TEXT", "__text", &size);
	uint32_t* hit = NULL;
	int hits = 0;
	for (unsigned long i = 0; text && i + 3 <= size / 4; i++)
		if (text[i] == 0xb9400508u && text[i + 1] == 0x531d7504u && text[i + 2] == 0xf9401821u) {
			hit = &text[i + 1];
			hits++;
		}
	if (hits != 1) {
		shim_logf("simshim: MTLCompiler render-target read flag: %d matches, not patched\n", hits);
		return;
	}
	uintptr_t page = (uintptr_t) hit & ~(uintptr_t) 4095;
	if (mprotect((void*) page, 4096, PROT_READ | PROT_WRITE) != 0) {
		shim_logf("simshim: MTLCompiler render-target read flag: mprotect %d\n", errno);
		return;
	}
	*hit = 0x52800024u;  // mov w4, #1
	mprotect((void*) page, 4096, PROT_READ | PROT_EXEC);
	// the translator drops every translated block that runs into these 4 bytes, ahead-of-time ones too (x86sim/dynarmic#7)
	sys_icache_invalidate(hit, 4);
	shim_logf("simshim: MTLCompiler allows colour attachment reads (framebuffer fetch)\n");
}
__attribute__((constructor)) static void shim_mtlc_setup(void)
{
	const char* e = getenv("X86SIM_METAL_FBFETCH");
	if (e && strcmp(e, "0") == 0)
		return;
	_dyld_register_func_for_add_image(shim_mtlc_added);
}

// x86Sim: Metal pipelines the compiler refuses, in any process: one line each on stderr (the app's console:
// `x86sim launch --console`, `x86sim logs`), with the functions and the compiler's message. Most apps drop such an error
// without a word and draw nothing, as Duolingo's Rive views did on device-built shaders; first 30 per process.
// X86SIM_METAL_ERRLOG=0: off.
static int shim_mtlerr_n;
static const char* shim_objc_str(id o)
{
	return o ? ((const char* (*)(id, SEL)) objc_msgSend)(o, sel_registerName("UTF8String")) : NULL;
}
static const char* shim_fn_name(id desc, const char* getter)
{
	id fn = desc ? ((id (*)(id, SEL)) objc_msgSend)(desc, sel_registerName(getter)) : nil;
	const char* s = fn ? shim_objc_str(((id (*)(id, SEL)) objc_msgSend)(fn, sel_registerName("name"))) : NULL;
	return s ? s : "-";
}
static void shim_mtlerr_say(const char* kind, id desc, bool render, id err)
{
	if (!err || __atomic_fetch_add(&shim_mtlerr_n, 1, __ATOMIC_RELAXED) >= 30)
		return;
	const char* msg = shim_objc_str(((id (*)(id, SEL)) objc_msgSend)(err, sel_registerName("localizedDescription")));
	if (render)
		shim_logf("simshim: Metal %s pipeline refused (vertex %s, fragment %s): %s\n", kind,
			shim_fn_name(desc, "vertexFunction"), shim_fn_name(desc, "fragmentFunction"), msg ? msg : "?");
	else
		shim_logf("simshim: Metal %s pipeline refused (%s): %s\n", kind, shim_fn_name(desc, "computeFunction"), msg ? msg : "?");
}
static id (*shim_rps_orig)(id, SEL, id, id*);
static id shim_rps(id self, SEL sel, id desc, id* err)
{
	id e = nil;
	id r = shim_rps_orig(self, sel, desc, err ? err : &e);
	if (!r)
		shim_mtlerr_say("render", desc, true, err ? *err : e);
	return r;
}
static id (*shim_rpso_orig)(id, SEL, id, unsigned long, id*, id*);
static id shim_rpso(id self, SEL sel, id desc, unsigned long opt, id* refl, id* err)
{
	id e = nil;
	id r = shim_rpso_orig(self, sel, desc, opt, refl, err ? err : &e);
	if (!r)
		shim_mtlerr_say("render", desc, true, err ? *err : e);
	return r;
}
static void (*shim_rpsa_orig)(id, SEL, id, void (^)(id, id));
// (simshim.c is C: a block does not retain the id it captures. The descriptor is retained here until the handler
// runs, or an app that released it after the call made the failure line read a freed object)
static void shim_rpsa(id self, SEL sel, id desc, void (^h)(id, id))
{
	if (desc)
		CFRetain((CFTypeRef) desc);
	shim_rpsa_orig(self, sel, desc, ^(id st, id err) {
		if (!st)
			shim_mtlerr_say("render", desc, true, err);
		if (desc)
			CFRelease((CFTypeRef) desc);
		if (h)
			h(st, err);
	});
}
static void (*shim_rpsoa_orig)(id, SEL, id, unsigned long, void (^)(id, id, id));
static void shim_rpsoa(id self, SEL sel, id desc, unsigned long opt, void (^h)(id, id, id))
{
	if (desc)
		CFRetain((CFTypeRef) desc);
	shim_rpsoa_orig(self, sel, desc, opt, ^(id st, id refl, id err) {
		if (!st)
			shim_mtlerr_say("render", desc, true, err);
		if (desc)
			CFRelease((CFTypeRef) desc);
		if (h)
			h(st, refl, err);
	});
}
static id (*shim_cpso_orig)(id, SEL, id, unsigned long, id*, id*);
static id shim_cpso(id self, SEL sel, id desc, unsigned long opt, id* refl, id* err)
{
	id e = nil;
	id r = shim_cpso_orig(self, sel, desc, opt, refl, err ? err : &e);
	if (!r)
		shim_mtlerr_say("compute", desc, false, err ? *err : e);
	return r;
}
static bool shim_mtlerr_on, shim_mtlerr_done;
static void shim_mtlerr_added(const struct mach_header* mh, intptr_t slide)
{
	(void) mh; (void) slide;
	Class d = __atomic_load_n(&shim_mtlerr_done, __ATOMIC_ACQUIRE) ? Nil : objc_getClass("MTLSimDevice");
	if (!d || __atomic_exchange_n(&shim_mtlerr_done, true, __ATOMIC_ACQ_REL))
		return;
	struct { const char* sel; IMP mine; void** orig; } h[] = {
		{"newRenderPipelineStateWithDescriptor:error:", (IMP) shim_rps, (void**) &shim_rps_orig},
		{"newRenderPipelineStateWithDescriptor:options:reflection:error:", (IMP) shim_rpso, (void**) &shim_rpso_orig},
		{"newRenderPipelineStateWithDescriptor:completionHandler:", (IMP) shim_rpsa, (void**) &shim_rpsa_orig},
		{"newRenderPipelineStateWithDescriptor:options:completionHandler:", (IMP) shim_rpsoa, (void**) &shim_rpsoa_orig},
		{"newComputePipelineStateWithDescriptor:options:reflection:error:", (IMP) shim_cpso, (void**) &shim_cpso_orig},
	};
	for (size_t i = 0; i < sizeof h / sizeof h[0]; i++) {
		Method m = class_getInstanceMethod(d, sel_registerName(h[i].sel));
		if (m) {
			*h[i].orig = (void*) method_getImplementation(m);  // the original first, as for shim_mtllib_init
			method_setImplementation(m, h[i].mine);
		}
	}
}
__attribute__((constructor)) static void shim_mtlerr_setup(void)
{
	const char* e = getenv("X86SIM_METAL_ERRLOG");
	if (e && strcmp(e, "0") == 0)
		return;
	shim_mtlerr_on = true;
	_dyld_register_func_for_add_image(shim_mtlerr_added);
}

// The device's limits (docs/METAL.md, "Device limits"; off by default). MTLSimDriver's MTLSimDevice answers fixed
// limits whatever the host can do: maxBufferLength 256 MB (`mov w0, #0x10000000`), recommendedMaxWorkingSetSize 0 (not
// forwarded from the host), featureProfile 1, whose limits table gives maxTotalComputeThreadsPerThreadgroup 512, and
// maxThreadsPerThreadgroup / threadgroup memory as the smaller of its own (512 x 512 x 512, 16 KB) and the host's.
// Every compute pipeline then gets the smaller of the device's total and the host's own per-pipeline value. Apps
// written for iPhone GPUs (1024 threads, 32 KB of threadgroup memory, buffers of GBs) stop there: MLX refuses a buffer
// past maxBufferLength, its copy kernels need a 1024-thread pipeline, and at a working set of 0 it counts itself over
// its memory limit at every step (it empties its buffer cache on each allocation and waits for all queued GPU work
// before each new one). Each limit has its own switch, unset = MTLSimDriver's value; X86SIM_METAL_LIMITS=gpu sets them
// all to what mtlvk and metal2vulkan back (a switch of its own still wins). A value past that, or not a whole number,
// is refused (logged; the limit keeps its default).
#define SHIM_LIM_MAX_BUFFER (2ull << 30)   // metal2vulkan-runtime's MAX_BUFFER_LENGTH (also mtlvk's HELLO)
#define SHIM_LIM_WORKING_SET (4ull << 30)  // the working set mtlvk's HELLO reports (linux/mtlvk conn.rs)
#define SHIM_LIM_MAX_THREADS 1024ull       // a pipeline's maximum in metal2vulkan; vkmtl's VKMTLDevice
#define SHIM_LIM_THREADS_W 1024ull         // vkmtl's maxThreadsPerThreadgroup (Vulkan's maxComputeWorkGroupSize)
#define SHIM_LIM_THREADS_H 1024ull
#define SHIM_LIM_THREADS_D 64ull
#define SHIM_LIM_TG_MEMORY 32768ull        // vkmtl's threadgroup memory
typedef struct { unsigned long width, height, depth; } shim_mtlsize;
// the values in effect; 0: MTLSimDriver's own (not hooked)
static unsigned long long shim_lim_buf, shim_lim_ws, shim_lim_total, shim_lim_tgmem;
static shim_mtlsize shim_lim_xyz;
static unsigned long shim_lim_buffer(id self, SEL sel) { (void) self; (void) sel; return (unsigned long) shim_lim_buf; }
static unsigned long long shim_lim_workset(id self, SEL sel) { (void) self; (void) sel; return shim_lim_ws; }
static unsigned long shim_lim_tot(id self, SEL sel) { (void) self; (void) sel; return (unsigned long) shim_lim_total; }
static unsigned long shim_lim_tgm(id self, SEL sel) { (void) self; (void) sel; return (unsigned long) shim_lim_tgmem; }
static shim_mtlsize shim_lim_threads(id self, SEL sel) { (void) self; (void) sel; return shim_lim_xyz; }
static const char* const shim_lim_keys[] = {"X86SIM_METAL_LIMITS", "X86SIM_METAL_MAX_BUFFER_MB", "X86SIM_METAL_WORKING_SET_MB",
	"X86SIM_METAL_MAX_THREADS", "X86SIM_METAL_THREADS_XYZ", "X86SIM_METAL_TG_MEMORY_KB"};
// One whole number from 1 to max, in `unit`s; false (and a log line) when it is something else
static bool shim_lim_parse(const char* key, const char* s, unsigned long long max, const char* unit, unsigned long long* out)
{
	char* end = NULL;
	errno = 0;
	unsigned long long v = (s[0] >= '0' && s[0] <= '9') ? strtoull(s, &end, 10) : 0;
	if (errno || !end || *end || v == 0 || v > max) {
		shim_logf("simshim: %s=%s refused: not a whole number from 1 to %llu%s (what mtlvk backs); keeping the default\n",
			key, s, max, unit);
		return false;
	}
	*out = v;
	return true;
}
static const char* shim_lim_env(const char* key)
{
	const char* e = getenv(key);
	return e && *e ? e : NULL;
}
// The values in effect from the environment (logs what it refuses); false when none differs from MTLSimDriver's
static bool shim_lim_read(const char* src[5])
{
	const char* preset = shim_lim_env("X86SIM_METAL_LIMITS");
	bool gpu = preset && strcmp(preset, "gpu") == 0;
	if (preset && !gpu)
		shim_logf("simshim: X86SIM_METAL_LIMITS=%s refused: the only preset is gpu; keeping MTLSimDriver's limits\n", preset);
	if (gpu) {
		shim_lim_buf = SHIM_LIM_MAX_BUFFER, shim_lim_ws = SHIM_LIM_WORKING_SET, shim_lim_total = SHIM_LIM_MAX_THREADS;
		shim_lim_xyz = (shim_mtlsize) {SHIM_LIM_THREADS_W, SHIM_LIM_THREADS_H, SHIM_LIM_THREADS_D};
		shim_lim_tgmem = SHIM_LIM_TG_MEMORY;
		for (int i = 0; i < 5; i++)
			src[i] = "gpu";
	}
	const char* e;
	unsigned long long v;
	if ((e = shim_lim_env("X86SIM_METAL_MAX_BUFFER_MB")) && shim_lim_parse("X86SIM_METAL_MAX_BUFFER_MB", e, SHIM_LIM_MAX_BUFFER >> 20, " MB", &v))
		shim_lim_buf = v << 20, src[0] = "X86SIM_METAL_MAX_BUFFER_MB";
	// the working set is advice (MTLDevice: how much memory the GPU can use without hurting performance): up to the
	// memory the phone has, which is the host's
	unsigned long long mem = 0;
	size_t len = sizeof mem;
	if (sysctlbyname("hw.memsize", &mem, &len, NULL, 0) != 0 || mem < (1ull << 30))
		mem = SHIM_LIM_WORKING_SET;
	if ((e = shim_lim_env("X86SIM_METAL_WORKING_SET_MB")) && shim_lim_parse("X86SIM_METAL_WORKING_SET_MB", e, mem >> 20, " MB", &v))
		shim_lim_ws = v << 20, src[1] = "X86SIM_METAL_WORKING_SET_MB";
	if ((e = shim_lim_env("X86SIM_METAL_MAX_THREADS")) && shim_lim_parse("X86SIM_METAL_MAX_THREADS", e, SHIM_LIM_MAX_THREADS, "", &v)) {
		shim_lim_total = v, src[2] = "X86SIM_METAL_MAX_THREADS";
		// a group of that many threads must also fit in one dimension: past MTLSimDriver's 512 x 512 the width and
		// height follow it (X86SIM_METAL_THREADS_XYZ sets them itself)
		if (v > 512 && shim_lim_xyz.width < v)
			shim_lim_xyz = (shim_mtlsize) {v, v, SHIM_LIM_THREADS_D}, src[3] = "X86SIM_METAL_MAX_THREADS";
	}
	if ((e = shim_lim_env("X86SIM_METAL_THREADS_XYZ"))) {
		unsigned long long w = 0, h = 0, d = 0;
		int n = -1;
		if (sscanf(e, "%llux%llux%llu%n", &w, &h, &d, &n) == 3 && n == (int) strlen(e) && w && h && d && w <= SHIM_LIM_THREADS_W
			&& h <= SHIM_LIM_THREADS_H && d <= SHIM_LIM_THREADS_D && (e[0] >= '0' && e[0] <= '9'))
			shim_lim_xyz = (shim_mtlsize) {w, h, d}, src[3] = "X86SIM_METAL_THREADS_XYZ";
		else
			shim_logf("simshim: X86SIM_METAL_THREADS_XYZ=%s refused: not WxHxD with each from 1 to %llux%llux%llu (what mtlvk "
				"backs); keeping the default\n", e, SHIM_LIM_THREADS_W, SHIM_LIM_THREADS_H, SHIM_LIM_THREADS_D);
	}
	if ((e = shim_lim_env("X86SIM_METAL_TG_MEMORY_KB")) && shim_lim_parse("X86SIM_METAL_TG_MEMORY_KB", e, SHIM_LIM_TG_MEMORY >> 10, " KB", &v))
		shim_lim_tgmem = v << 10, src[4] = "X86SIM_METAL_TG_MEMORY_KB";
	return shim_lim_buf || shim_lim_ws || shim_lim_total || shim_lim_xyz.width || shim_lim_tgmem;
}
static bool shim_mtllim_on, shim_mtllim_done;
static void shim_mtllim_added(const struct mach_header* mh, intptr_t slide)
{
	(void) mh; (void) slide;
	Class d = __atomic_load_n(&shim_mtllim_done, __ATOMIC_ACQUIRE) ? Nil : objc_getClass("MTLSimDevice");
	if (!d || __atomic_exchange_n(&shim_mtllim_done, true, __ATOMIC_ACQ_REL))
		return;
	const char* src[5] = {0};
	if (!shim_lim_read(src))
		return;
	// Q: unsigned long; {?=QQQ}: MTLSize. class_replaceMethod adds the method to MTLSimDevice when only its superclass
	// (_MTLDevice) has it, so other devices keep theirs. Only the limits set are replaced.
	struct { const char* sel; IMP mine; const char* types; bool set; } h[] = {
		{"maxBufferLength", (IMP) shim_lim_buffer, "Q16@0:8", shim_lim_buf != 0},
		{"recommendedMaxWorkingSetSize", (IMP) shim_lim_workset, "Q16@0:8", shim_lim_ws != 0},
		{"maxTotalComputeThreadsPerThreadgroup", (IMP) shim_lim_tot, "Q16@0:8", shim_lim_total != 0},
		{"maxThreadsPerThreadgroup", (IMP) shim_lim_threads, "{?=QQQ}16@0:8", shim_lim_xyz.width != 0},
		{"maxThreadgroupMemoryLength", (IMP) shim_lim_tgm, "Q16@0:8", shim_lim_tgmem != 0},
		{"maxComputeThreadgroupMemory", (IMP) shim_lim_tgm, "Q16@0:8", shim_lim_tgmem != 0},
	};
	for (size_t i = 0; i < sizeof h / sizeof h[0]; i++)
		if (h[i].set)
			class_replaceMethod(d, sel_registerName(h[i].sel), h[i].mine, h[i].types);
	const char* own = "MTLSimDriver's";
	shim_logf("simshim: Metal limits: maxBufferLength %llu MB (%s), recommendedMaxWorkingSetSize %llu MB (%s), "
		"maxTotalComputeThreadsPerThreadgroup %llu (%s), maxThreadsPerThreadgroup %lux%lux%lu (%s), threadgroup memory %llu KB (%s)\n",
		shim_lim_buf ? shim_lim_buf >> 20 : 256, src[0] ? src[0] : own, shim_lim_ws >> 20, src[1] ? src[1] : own,
		shim_lim_total ? shim_lim_total : 512, src[2] ? src[2] : own, shim_lim_xyz.width ? shim_lim_xyz.width : 512,
		shim_lim_xyz.width ? shim_lim_xyz.height : 512, shim_lim_xyz.width ? shim_lim_xyz.depth : 64, src[3] ? src[3] : own,
		shim_lim_tgmem ? shim_lim_tgmem >> 10 : 16, src[4] ? src[4] : own);
}
__attribute__((constructor)) static void shim_mtllim_setup(void)
{
	for (size_t i = 0; i < sizeof shim_lim_keys / sizeof shim_lim_keys[0]; i++)
		if (shim_lim_env(shim_lim_keys[i])) {
			shim_mtllim_on = true;
			_dyld_register_func_for_add_image(shim_mtllim_added);
			return;
		}
}

#if TARGET_OS_IOS
// MTLSimDriver writes a command buffer into blocks of 64 KB and sends each whole to metalhostd, however little it holds.
// libxpc puts data over 16 KB in a memory entry of its own: a port and several darlingserver calls on both sides, and in
// metalhostd a mapping, a 64 KB copy and an unmap, for each of the ~58 blocks of a frame while a list scrolls. A block
// begins with the length of what it holds (these 4 bytes too), and the reader (MetalSerializer, decodeSegments:) cuts it
// to that before it reads on. So a block that holds little enough to travel in the message is sent as just that.
#define SHIM_SEG_BLOCK 0x10000
#define SHIM_SEG_INLINE 0x4000   // the most libxpc sends in the message (_xpc_data_serialize)
static __thread bool shim_seg_submitting;
static void (*shim_seg_submit_orig)(id, SEL, const id*, unsigned long);
static void shim_seg_submit(id self, SEL sel, const id* cbs, unsigned long n)
{
	shim_seg_submitting = true;
	shim_seg_submit_orig(self, sel, cbs, n);
	shim_seg_submitting = false;
}
static xpc_object_t shim_xpc_data_create_with_dispatch_data(dispatch_data_t d)
{
	__block xpc_object_t held = NULL;
	if (shim_seg_submitting && dispatch_data_get_size(d) == SHIM_SEG_BLOCK)
		dispatch_data_apply(d, ^bool(dispatch_data_t region, size_t offset, const void* p, size_t n) {
			(void) region; (void) offset;
			const uint32_t length = *(const uint32_t*) p;
			if (n == SHIM_SEG_BLOCK && length >= 8 && length <= SHIM_SEG_INLINE)
				held = xpc_data_create(p, length);
			return false;
		});
	return held ? held : SHIM_REAL(xpc_data_create_with_dispatch_data)(d);
}
DYLD_INTERPOSE(shim_xpc_data_create_with_dispatch_data, xpc_data_create_with_dispatch_data)
static bool shim_seg_done;
static void shim_seg_added(const struct mach_header* mh, intptr_t slide)
{
	(void) mh; (void) slide;
	Class q = __atomic_load_n(&shim_seg_done, __ATOMIC_ACQUIRE) ? Nil : objc_getClass("MTLSimCommandQueue");
	Method m = q ? class_getInstanceMethod(q, sel_registerName("submitCommandBuffers:count:")) : NULL;
	if (!m || __atomic_exchange_n(&shim_seg_done, true, __ATOMIC_ACQ_REL))
		return;
	shim_seg_submit_orig = (void*) method_getImplementation(m);  // the original first, as for shim_mtllib_init
	method_setImplementation(m, (IMP) shim_seg_submit);
}
__attribute__((constructor)) static void shim_seg_setup(void)
{
	_dyld_register_func_for_add_image(shim_seg_added);
}
#endif

// dyld calls the add-image callbacks of a dlopen before the image's classes are registered: Metal loads its
// simulator driver (MTLSimDriver, MTLSimDevice) with dlopen when the first device is made, so a process that loaded
// nothing after it never got the pipeline hook (and one that dlopens Metal itself, the library hook). After the real
// dlopen returns its classes are there: the hooks not in yet are tried again.
// The real one is dlopen_from with the caller's address: dyld resolves @loader_path and the caller's LC_RPATH from
// the address dlopen was called from, which behind this interposer was libsimshim (a dlopen("@loader_path/x") looked
// in host/simshim/arm64/compat). Both through SHIM_REAL (#231).
extern void* dlopen_from(const char* path, int mode, void* addressInCaller) __attribute__((weak_import));
static void shim_applibs_load(void);
void shim_arkit_load(void);   // simshim_arkit.c
void shim_nfc_load(void);   // simshim_nfc.c
static void* shim_metal_dlopen(const char* path, int mode)
{
	void* caller = __builtin_return_address(0);
	void* h = &dlopen_from ? SHIM_REAL(dlopen_from)(path, mode, caller) : SHIM_REAL(dlopen)(path, mode);
	if (h && shim_mtllib_on && !__atomic_load_n(&shim_mtllib_done, __ATOMIC_ACQUIRE))
		shim_mtllib_added(NULL, 0);
	if (h && shim_mtlerr_on && !__atomic_load_n(&shim_mtlerr_done, __ATOMIC_ACQUIRE))
		shim_mtlerr_added(NULL, 0);
	if (h && shim_mtllim_on && !__atomic_load_n(&shim_mtllim_done, __ATOMIC_ACQUIRE))
		shim_mtllim_added(NULL, 0);
#if TARGET_OS_IOS
	if (h && !__atomic_load_n(&shim_seg_done, __ATOMIC_ACQUIRE))
		shim_seg_added(NULL, 0);
#endif
	if (h && !__atomic_load_n(&shim_fp_home_done, __ATOMIC_ACQUIRE))
		shim_fp_home_added(NULL, 0);
	if (h) {
		shim_applibs_load();
		shim_arkit_load();
		shim_nfc_load();
	}
	return h;
}
DYLD_INTERPOSE(shim_metal_dlopen, dlopen)

// Platforms 2 debug (X86SIM_XR_INLOG=1): what RealitySimulation's digitizer input sees
extern int64_t IOHIDEventGetIntegerValue(void*, uint32_t) __attribute__((weak_import));
extern uint64_t IOHIDEventGetSenderID(void*) __attribute__((weak_import));
extern uint32_t IOHIDEventGetType(void*) __attribute__((weak_import));
extern CFArrayRef IOHIDEventGetChildren(void*) __attribute__((weak_import));
static void (*in_handle_orig)(id, SEL, void*);
static void in_handle(id self, SEL sel, void* ev)
{
	if (ev && IOHIDEventGetType) {
		CFArrayRef ch = IOHIDEventGetChildren(ev);
		shim_logf("simshim: RSDigitizerInput event type %u sender %#llx field6 %lld children %ld\n", IOHIDEventGetType(ev),
			(unsigned long long) IOHIDEventGetSenderID(ev), (long long) IOHIDEventGetIntegerValue(ev, 6), ch ? (long) CFArrayGetCount(ch) : -1L);
	}
	in_handle_orig(self, sel, ev);
}
static void in_added(const struct mach_header* mh, intptr_t slide)
{
	(void) mh; (void) slide;
	static bool done;
	Class c = objc_getClass("RSDigitizerInput");
	Method m = c ? class_getInstanceMethod(c, sel_registerName("handleEvent:")) : NULL;
	if (done || !m) return;
	done = true;
	in_handle_orig = (void (*)(id, SEL, void*)) method_setImplementation(m, (IMP) in_handle);
	shim_logf("simshim: hooked RSDigitizerInput handleEvent:\n");
}
// X86SIM_XR_HOOKS="Class:sel,Class:sel" (debug): log each call of these one-argument methods (first 40 per method)
#define HK_MAX 8
static struct { char cls[96], sel[96]; IMP orig; int n; bool done; } hk[HK_MAX];
static int hk_count;
#define HK_FN(k) static void* hk_fn##k(id self, SEL sel, void* a) { \
	if (hk[k].n++ < 40) { \
		uint32_t t = (a && IOHIDEventGetType && strstr(hk[k].sel, "vent")) ? IOHIDEventGetType(a) : 0; \
		shim_logf("simshim: hook -[%s %s] arg %p (hid type %u)\n", hk[k].cls, hk[k].sel, a, t); } \
	void* r = ((void* (*)(id, SEL, void*)) hk[k].orig)(self, sel, a); \
	if (hk[k].n < 40) shim_logf("simshim: hook -[%s %s] -> %p\n", hk[k].cls, hk[k].sel, r); \
	return r; }
HK_FN(0) HK_FN(1) HK_FN(2) HK_FN(3) HK_FN(4) HK_FN(5) HK_FN(6) HK_FN(7)
static IMP hk_fns[HK_MAX] = { (IMP) hk_fn0, (IMP) hk_fn1, (IMP) hk_fn2, (IMP) hk_fn3, (IMP) hk_fn4, (IMP) hk_fn5, (IMP) hk_fn6, (IMP) hk_fn7 };
static void hk_added(const struct mach_header* mh, intptr_t slide)
{
	(void) mh; (void) slide;
	for (int k = 0; k < hk_count; k++) {
		if (hk[k].done) continue;
		Class c = objc_getClass(hk[k].cls);
		Method m = c ? class_getInstanceMethod(c, sel_registerName(hk[k].sel)) : NULL;
		if (!m) continue;
		hk[k].done = true;
		hk[k].orig = method_setImplementation(m, hk_fns[k]);
		shim_logf("simshim: hooked -[%s %s]\n", hk[k].cls, hk[k].sel);
	}
}
__attribute__((constructor)) static void shim_in_init(void)
{
	if (getenv("X86SIM_XR_INLOG")) _dyld_register_func_for_add_image(in_added);
	const char* h = getenv("X86SIM_XR_HOOKS");
	if (!h) return;
	char buf[1024];
	snprintf(buf, sizeof buf, "%s", h);
	for (char *save = NULL, *t = strtok_r(buf, ",", &save); t && hk_count < HK_MAX; t = strtok_r(NULL, ",", &save)) {
		char* c = strchr(t, ':');
		if (!c) continue;
		*c = 0;
		snprintf(hk[hk_count].cls, sizeof hk[0].cls, "%s", t);
		snprintf(hk[hk_count].sel, sizeof hk[0].sel, "%s", c + 1);
		hk_count++;
	}
	_dyld_register_func_for_add_image(hk_added);
}

__attribute__((constructor)) static void shim_wb_init(void)
{
	const char* e = getenv("X86SIM_XR_PULSE");
	if (strcmp(getprogname(), "wakeboardd") || (e && *e == '1')) return;
	if (getenv("X86SIM_XR_ERRLOG")) {
		Method m = class_getClassMethod(objc_getClass("NSError"), sel_registerName("errorWithDomain:code:userInfo:"));
		if (m) orig_err = (void*)method_setImplementation(m, (IMP)dbg_err);
		_dyld_register_func_for_add_image(dbg_add_image);
	}
	sem_unlink("wakeboard.is-running");   // left by a wakeboardd that crashed: its successor got EACCES and aborted
	sem_t* s = sem_open("wakeboardd.first-boot", O_CREAT, 0644, 1);
	if (s == SEM_FAILED) { shim_logf("simshim: wakeboardd.first-boot: %d\n", errno); return; }
	sem_trywait(s);   // take the count if there is one, then give one back: exactly one either way
	sem_post(s);
	shim_logf("simshim: wakeboardd.first-boot given a count (no boot pulse)\n");
	// EXPERIMENT (Platforms 2): the compositor's state machine goes to Run (7) only while its "run requested" byte is
	// set (a layer asked for the display); otherwise it settles in Idle / DisplayOff and its real-time render context
	// never starts, so no layer ever gets the frame pacing it waits for. The read of that byte (ldarb w23 at
	// 0x10001a4f4 in wakeboardd 24N120) becomes mov w23, #1.
	const char* r = getenv("X86SIM_XR_RUN");
	if (r && *r == '0') return;
	const struct mach_header* mh = NULL;
	for (uint32_t i = 0; i < _dyld_image_count(); i++) {
		const char* n = _dyld_get_image_name(i);
		if (n && strlen(n) >= 23 && !strcmp(n + strlen(n) - 23, "/usr/libexec/wakeboardd")) { mh = _dyld_get_image_header(i); break; }
	}
	if (!mh) { shim_logf("simshim: wakeboardd image not found\n"); return; }
	// and from Idle the target is 4 - display-on (DisplayOff, or Idle): mov w8, #4 at 0x10001a4a0 becomes #7 (Run)
	uint32_t* insn = (uint32_t*)((uintptr_t)mh + (0x10001a4f4 - 0x100000000));
	uint32_t* insn2 = (uint32_t*)((uintptr_t)mh + (0x10001a4a0 - 0x100000000));
	if (*insn != 0x08dffd17u || *insn2 != 0x52800088u) { shim_logf("simshim: wakeboardd run check not found (%#x %#x)\n", *insn, *insn2); return; }
	uintptr_t page = (uintptr_t)insn2 & ~(uintptr_t)4095;
	if (mprotect((void*)page, 8192, PROT_READ | PROT_WRITE) != 0) { shim_logf("simshim: mprotect %d\n", errno); return; }
	*insn = 0x52800037u;    // mov w23, #1
	*insn2 = 0x528000e8u;   // mov w8, #7
	mprotect((void*)page, 8192, PROT_READ | PROT_EXEC);
	sys_icache_invalidate(insn2, 0x60);
	shim_logf("simshim: wakeboardd always runs its compositor\n");
}

// x86Sim Platforms 2 (visionOS): RealityKit's spatial audio. When its PHASE engine fails to start (here AudioToolbox's
// AQME finds no "Default-InputOutput" device: AudioIOUnit::Initialize -10851), REPHASEContext still turns every
// scene-understanding mesh into an audio occluder, and -[PHASEMaterial initWithEngine:...] throws "Cannot create a
// PHASEMaterial with nil or invalid PHASEEngine": backboardd (the RealityKit render server) aborted every few seconds
// and the compositor never got a frame. Without an engine the occluder calls do nothing (occluders only shape sound).
static id (*shim_re_create_orig)(id, SEL, const void*);
static void (*shim_re_void_orig[4])(id, SEL, const void*);
static bool shim_re_noengine(id self)
{
	id e = ((id (*)(id, SEL)) objc_msgSend)(self, sel_registerName("maybeEngine"));
	static bool said;
	if (!e && !said) {
		said = true;
		shim_log("simshim: RealityKit has no audio engine: audio occluders skipped\n", 65);
	}
	return e == nil;
}
static id shim_re_create(id self, SEL sel, const void* o)
{
	return shim_re_noengine(self) ? nil : shim_re_create_orig(self, sel, o);
}
#define SHIM_RE_VOID(k) static void shim_re_void##k(id self, SEL sel, const void* o) \
	{ if (!shim_re_noengine(self)) shim_re_void_orig[k](self, sel, o); }
SHIM_RE_VOID(0) SHIM_RE_VOID(1) SHIM_RE_VOID(2) SHIM_RE_VOID(3)
static void shim_re_added(const struct mach_header* mh, intptr_t slide)
{
	static bool done;
	(void) mh; (void) slide;
	if (done)
		return;
	Class c = objc_getClass("REPHASEContext");
	if (!c || !class_getInstanceMethod(c, sel_registerName("maybeEngine")))
		return;
	done = true;
	Method m = class_getInstanceMethod(c, sel_registerName("createPHASEShapeAndOccluder:"));
	if (m)
		shim_re_create_orig = (id (*)(id, SEL, const void*)) method_setImplementation(m, (IMP) shim_re_create);
	static const char* const sels[4] = { "addOccluder:", "updateOccluder:", "applyOccluderAdditions:", "applyOccluderUpdates:" };
	IMP imps[4] = { (IMP) shim_re_void0, (IMP) shim_re_void1, (IMP) shim_re_void2, (IMP) shim_re_void3 };
	for (int k = 0; k < 4; k++) {
		m = class_getInstanceMethod(c, sel_registerName(sels[k]));
		if (m)
			shim_re_void_orig[k] = (void (*)(id, SEL, const void*)) method_setImplementation(m, imps[k]);
	}
}
__attribute__((constructor)) static void shim_re_init(void)
{
	_dyld_register_func_for_add_image(shim_re_added);
}

// x86Sim Platforms 2 (visionOS): SurfBoard blanks the headset like a phone's auto-lock. Without user activity its
// user-active display assertion lapses right after boot ("Display assertions updated ... displayActive: 0" ->
// "Transitioning headset to not in use..." -> "Display will blank"), it locks the system and RealitySimulation puts its
// black reveal dome back over everything ("SurfBoard Display Blank" obscure assertion): the simulator showed black.
// A simulator display stays on (as the iOS simulator's never auto-locks). X86SIM_XR_BLANK=1 keeps SurfBoard's behavior.
// -[SFBDisplayController _queue_blankHeadsetIfNeeded:] is objc_direct (no method to swizzle): its first instruction
// (sub sp, sp, #0x50 at 0x22d278 in SurfBoardFramework 24N120) becomes ret.
__attribute__((constructor)) static void shim_sfb_init(void)
{
	const char* e = getenv("X86SIM_XR_BLANK");
	if ((e && *e == '1') || strcmp(getprogname(), "SurfBoard"))
		return;
	const struct mach_header* mh = NULL;
	for (uint32_t i = 0; i < _dyld_image_count(); i++) {
		const char* n = _dyld_get_image_name(i);
		size_t l = n ? strlen(n) : 0;
		if (l >= 19 && !strcmp(n + l - 19, "/SurfBoardFramework")) { mh = _dyld_get_image_header(i); break; }
	}
	if (!mh) { shim_logf("simshim: SurfBoardFramework not loaded: headset blank kept\n"); return; }
	// and -[SFBDisplayController _queue_acquireUserPresentDisplayBlankAssertionIfNeeded] (direct too, 0x22ca34: cbz x0),
	// which obscures the display while no user presence is detected
	uint32_t* insn = (uint32_t*)((uintptr_t)mh + 0x22d278);
	uint32_t* insn2 = (uint32_t*)((uintptr_t)mh + 0x22ca34);
	if (*insn != 0xd10143ffu || *insn2 != 0xb40006c0u) {
		shim_logf("simshim: SurfBoard headset blank not found (%#x %#x): kept\n", *insn, *insn2);
		return;
	}
	uintptr_t page = (uintptr_t)insn2 & ~(uintptr_t)4095;
	if (mprotect((void*)page, 8192, PROT_READ | PROT_WRITE) != 0) { shim_logf("simshim: mprotect %d\n", errno); return; }
	*insn = 0xd65f03c0u;   // ret
	*insn2 = 0xd65f03c0u;  // ret
	mprotect((void*)page, 8192, PROT_READ | PROT_EXEC);
	sys_icache_invalidate(insn2, 0x848);
	shim_logf("simshim: SurfBoard never blanks the headset (simulator display stays on)\n");
}

// x86Sim Platforms 2 (visionOS): a worn headset. SurfBoard counts a user as present from the headset's gaze or
// proximity signals (in Xcode, Simulator.app feeds gaze samples: -[SFBHeadset _simulator_updateGazeSample:error:]).
// With neither, the headset is never "in use": the system stays locked from boot ("Performing keybag lock
// immediately", isLayoutLocked 1), the Digital Crown's Home UI is refused ("Cannot show home when device is not
// allowing it") and the lock screen never comes up. Here the headset reports proximity, as one being worn does:
// -[SFBHeadset isProximityPresent] answers YES and the presence monitor gets the don event its headset would send.
// X86SIM_XR_PRESENCE=0: no simulated wearer.
static Boolean (*shim_sfb_prox_orig)(id, SEL);
static id (*shim_sfb_upm_init_orig)(id, SEL, id, id);
static Boolean shim_sfb_prox(id self, SEL sel)
{
	(void) self; (void) sel;
	return true;
}
static id shim_sfb_upm_init(id self, SEL sel, id headset, id queue)
{
	id m = shim_sfb_upm_init_orig(self, sel, headset, queue);
	if (!m || !headset || !queue)
		return m;
	SEL don = sel_registerName("headset:proximityPresenceDidChange:timestamp:");
	Method dm = class_getInstanceMethod(object_getClass(m), don);
	if (!dm) { shim_log("simshim: SFBUserPresenceMonitor has no proximity handler\n", 57); return m; }
	char t[16] = { 0 };
	method_getArgumentType(dm, 4, t, sizeof t);
	bool dbl = t[0] == 'd';
	dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC), (dispatch_queue_t) queue, ^{
		if (dbl)
			((void (*)(id, SEL, id, BOOL, double)) objc_msgSend)(m, don, headset, YES, (double) clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1e9);
		else
			((void (*)(id, SEL, id, BOOL, uint64_t)) objc_msgSend)(m, don, headset, YES, mach_absolute_time());
		shim_log("simshim: simulated headset worn (proximity present)\n", 52);
	});
	return m;
}
// and the unlock that follows a wearer on a device without a passcode: SurfBoard locks the keybag at boot and only a
// lock screen interaction (SleepLockScreen, never shown here) asks to unlock. -[SFBLockScreenController
// unlockWithRequest:completion:] with an SFBSUnlockRequest, sent on the display controller's queue.
static void (*shim_sfb_setlsc_orig)(id, SEL, id);
static void shim_sfb_setlsc(id self, SEL sel, id lsc)
{
	shim_sfb_setlsc_orig(self, sel, lsc);
	if (!lsc)
		return;
	id q = ((id (*)(id, SEL)) objc_msgSend)(self, sel_registerName("queue"));
	Class rc = objc_getClass("SFBSUnlockRequest");
	if (!q || !rc) { shim_log("simshim: no queue or SFBSUnlockRequest: no boot unlock\n", 55); return; }
	CFRetain((CFTypeRef) lsc);
	dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 4 * NSEC_PER_SEC), (dispatch_queue_t) q, ^{
		id req = ((id (*)(id, SEL, id)) objc_msgSend)(((id (*)(id, SEL)) objc_msgSend)((id) rc, sel_registerName("alloc")),
			sel_registerName("initWithReason:"), (id) CFSTR("x86Sim simulated wearer"));
		((void (*)(id, SEL, id, void (^)(id, id))) objc_msgSend)(lsc, sel_registerName("unlockWithRequest:completion:"), req,
			^(id a, id b) {
				char m[200];
				int k = snprintf(m, sizeof m, "simshim: boot unlock finished (%p %p)\n", (void*) a, (void*) b);
				shim_log(m, k);
			});
		// then what a headset's transition to in use tells its observers: -[SFBDisplayController
		// _observers_displayControllerDidUnblankHeadset:] (objc_direct: self in x0, the headset in x1). The headset
		// already counts as in use here (queuedState 2: _queue_unblankHeadsetIfNeeded: returns at once), so the
		// cover sheet never heard of a display that is on (_displayIsOn) and kept the layout locked (no Home View)
		const struct mach_header* fh = NULL;
		for (uint32_t i = 0; i < _dyld_image_count(); i++) {
			const char* n = _dyld_get_image_name(i);
			size_t l = n ? strlen(n) : 0;
			if (l >= 19 && !strcmp(n + l - 19, "/SurfBoardFramework")) { fh = _dyld_get_image_header(i); break; }
		}
		Ivar hv = class_getInstanceVariable(object_getClass(self), "_headset");
		uint32_t* fn = fh ? (uint32_t*)((uintptr_t)fh + 0x22d904) : NULL;
		if (!fn || !hv || *fn != 0xaa1e03e2u) { shim_log("simshim: headset unblank not found\n", 35); return; }
		id hs = object_getIvar(self, hv);
		((void (*)(id, id)) fn)(self, hs);
		shim_log("simshim: display on (observers told)\n", 37);
		shim_log("simshim: boot unlock requested\n", 31);
	});
}
static void shim_sfb_presence_added(const struct mach_header* mh, intptr_t slide)
{
	static bool done;
	(void) mh; (void) slide;
	if (done)
		return;
	Class h = objc_getClass("SFBHeadset"), u = objc_getClass("SFBUserPresenceMonitor");
	Method hp = h ? class_getInstanceMethod(h, sel_registerName("isProximityPresent")) : NULL;
	Method ui = u ? class_getInstanceMethod(u, sel_registerName("initWithHeadset:queue:")) : NULL;
	if (!hp || !ui)
		return;
	done = true;
	shim_sfb_prox_orig = (Boolean (*)(id, SEL)) method_setImplementation(hp, (IMP) shim_sfb_prox);
	shim_sfb_upm_init_orig = (id (*)(id, SEL, id, id)) method_setImplementation(ui, (IMP) shim_sfb_upm_init);
	Class dc = objc_getClass("SFBDisplayController");
	Method sl = dc ? class_getInstanceMethod(dc, sel_registerName("setLockScreenController:")) : NULL;
	if (sl)
		shim_sfb_setlsc_orig = (void (*)(id, SEL, id)) method_setImplementation(sl, (IMP) shim_sfb_setlsc);
	shim_log("simshim: hooked SurfBoard headset presence\n", 43);
}
__attribute__((constructor)) static void shim_sfb_presence_init(void)
{
	const char* e = getenv("X86SIM_XR_PRESENCE");
	if (!strcmp(getprogname(), "SurfBoard") && !(e && *e == '0'))
		_dyld_register_func_for_add_image(shim_sfb_presence_added);
}

__attribute__((constructor)) static void shim_pb_init(void)
{
	const char* e = getenv("X86SIM_TV_SLEEP");
	if (!strcmp(getprogname(), "PineBoard") && !(e && *e == '1'))
		_dyld_register_func_for_add_image(shim_pb_added);
}

// x86Sim: button haptics. backboardd's BKButtonHapticsController enters a dispatch group, asks ButtonResolver
// -[BRButtonResolverController scheduleReadyNotificationOnDispatchQueue:withBlock:] and leaves the group in that block;
// every later haptics configuration waits on the group first (_configureAsyncWithBlock: -> dispatch_group_wait
// forever). ButtonResolver reports ready only once the button-haptics hardware answers, and there is none here: the
// first side-button press (lock) queued a configuration that never ran, and the unlock that followed froze the phone
// (SpringBoard's AnimationKit waited on it with the screen dimmed). The block now also runs 2 s after it was scheduled
// if ButtonResolver has not called it, and runs once either way: no hardware, zero haptic slots.
static IMP shim_br_ready_orig;
static void shim_br_ready(id self, SEL sel, dispatch_queue_t q, void (^blk)(void))
{
	if (!blk || !q) {
		((void (*)(id, SEL, dispatch_queue_t, void (^)(void))) shim_br_ready_orig)(self, sel, q, blk);
		return;
	}
	int* fired = calloc(1, sizeof(int));
	void (^b)(void) = Block_copy(blk);
	void (^once)(void) = ^{
		if (__sync_bool_compare_and_swap(fired, 0, 1))
			b();
	};
	((void (*)(id, SEL, dispatch_queue_t, void (^)(void))) shim_br_ready_orig)(self, sel, q, once);
	dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC), q, ^{
		if (__sync_bool_compare_and_swap(fired, 0, 1)) {
			shim_log("simshim: ButtonResolver not ready after 2 s (no button haptics hardware): ready block run\n", 90);
			b();
		}
	});
}
static void shim_br_added(const struct mach_header* mh, intptr_t slide)
{
	if (shim_br_ready_orig)
		return;
	Class c = objc_getClass("BRButtonResolverController");
	Method m = c ? class_getInstanceMethod(c, sel_registerName("scheduleReadyNotificationOnDispatchQueue:withBlock:")) : NULL;
	if (m)
		shim_br_ready_orig = method_setImplementation(m, (IMP) shim_br_ready);
}
__attribute__((constructor)) static void shim_br_init(void)
{
	_dyld_register_func_for_add_image(shim_br_added);
}

// x86Sim (arm64, Speed 11): iconservicesagent keeps its icon store (IconsCache/<uuid>/, which also holds the Metal
// shader cache __METAL_CACHE__ it points MTLSetShaderCachePath at) only if the store directory's owner is
// "_iconservices", the daemon's user on a device. Here every process runs as the host user, so the store was wiped
// at every launch ("one or more preconditions have been met to delete previous cache"): every boot re-rendered all
// icons and MTLCompilerService recompiled RenderBox's pipelines (~12 CPU-s, home 8-11 s later). In iconservicesagent
// only, a file owned by our own uid reports "_iconservices" as its owner account name.
static IMP shim_owner_orig[2];
static id shim_owner_name(id self, SEL sel, int k)
{
	id num = ((id (*)(id, SEL)) objc_msgSend)(self, sel_registerName("fileOwnerAccountID"));
	if (num && ((unsigned (*)(id, SEL)) objc_msgSend)(num, sel_registerName("unsignedIntValue")) == getuid())
		return (id) CFSTR("_iconservices");
	return ((id (*)(id, SEL)) shim_owner_orig[k])(self, sel);
}
static id shim_owner_name0(id self, SEL sel) { return shim_owner_name(self, sel, 0); }
static id shim_owner_name1(id self, SEL sel) { return shim_owner_name(self, sel, 1); }
static void shim_owner_added(const struct mach_header* mh, intptr_t slide)
{
	static const char* cls[2] = { "NSDictionary", "NSFileAttributes" };
	static const IMP imp[2] = { (IMP) shim_owner_name0, (IMP) shim_owner_name1 };
	SEL sel = sel_registerName("fileOwnerAccountName");
	for (int k = 0; k < 2; k++) {
		Class c = shim_owner_orig[k] ? Nil : objc_getClass(cls[k]);
		if (!c)
			continue;
		// only a method the class itself defines (NSFileAttributes may inherit NSDictionary's)
		unsigned n = 0;
		Method* ms = class_copyMethodList(c, &n);
		for (unsigned i = 0; i < n; i++)
			if (method_getName(ms[i]) == sel) {
				shim_owner_orig[k] = method_setImplementation(ms[i], imp[k]);
				char b[96]; int l = snprintf(b, sizeof b, "simshim: hooked %s fileOwnerAccountName\n", cls[k]); shim_log(b, l);
			}
		free(ms);
	}
}
__attribute__((constructor)) static void shim_owner_init(void)
{
	if (!strcmp(getprogname(), "iconservicesagent"))
		_dyld_register_func_for_add_image(shim_owner_added);
}

// x86Sim fidelity: the simulated user's own uid has no account in the simulator. On a Mac every simulator process runs
// as the host user, whose account is in Directory Services, not in the host's /etc/passwd, and the simulator's
// libsystem_info has no Directory Services module (cache, file, mdns): getpwuid of its own uid finds nothing, and
// FileManager's attributes of the app's own files carry NSFileOwnerAccountID but no NSFileOwnerAccountName (the group,
// staff, is in the host's /etc/group). Here that uid is Darling's user (root, or the invoking Linux user), which
// Darling's /etc/passwd lists, so x86Sim answered "root". Lookups of other uids, and by name, are unchanged.
static struct passwd* shim_getpwuid(uid_t uid)
{
	if (uid == getuid())
		return NULL;
	return getpwuid(uid);
}
DYLD_INTERPOSE(shim_getpwuid, getpwuid)
static int shim_getpwuid_r(uid_t uid, struct passwd* pw, char* buf, size_t len, struct passwd** result)
{
	if (uid == getuid()) {
		*result = NULL;
		return 0;
	}
	return getpwuid_r(uid, pw, buf, len, result);
}
DYLD_INTERPOSE(shim_getpwuid_r, getpwuid_r)

// x86Sim (arm64, Speed 24): the simulator build of RunningBoard never suspends an app whose Info.plist lists the
// "audio" background mode (-[RBProcess _lock_suspend]: "Ignoring suspend because this process is simulated and has
// background audio capabilities"; a device suspends it unless it holds a running assertion, e.g. while it plays).
// Maps and Health stayed running in the background after every use (~1 GB each; jetsam only reclaims suspended
// processes). _lock_suspend is objc_direct (not swizzlable): -supportsBackgroundAudio answers NO when called from
// that one site, found by its log string in RunningBoard's __TEXT (the bl right before the cbz w0 that skips the
// message), so it holds for any runtime's build. The audio domain checks (RBPropertyDomainRestriction) see the
// real value. An app that plays (host/simaudio/playing.h) keeps the real answer there too, and runs on.
static uintptr_t shim_rb_site;   // return address of _lock_suspend's [props supportsBackgroundAudio]
static IMP shim_rb_audio_orig[2];
static BOOL shim_rb_playing(id props)
{
	int fd = playing_open(((CFStringRef (*)(id, SEL)) objc_msgSend)(props, sel_registerName("bundleIdentifier")), 0);
	BOOL held = fd >= 0 && flock(fd, LOCK_SH | LOCK_NB) && errno == EWOULDBLOCK;
	if (fd >= 0)
		close(fd);
	return held;
}
static BOOL shim_rb_audio(id self, SEL sel, int k, uintptr_t ret)
{
	BOOL r = ((BOOL (*)(id, SEL)) shim_rb_audio_orig[k])(self, sel);
	if (ret != shim_rb_site || !r || shim_rb_playing(self))
		return r;
	static int n;
	if (n++ < 20)
		shim_log("simshim: RunningBoard suspends a background-audio app\n", 54);
	return NO;
}
__attribute__((noinline)) static BOOL shim_rb_audio0(id self, SEL sel) { return shim_rb_audio(self, sel, 0, (uintptr_t) __builtin_return_address(0)); }
__attribute__((noinline)) static BOOL shim_rb_audio1(id self, SEL sel) { return shim_rb_audio(self, sel, 1, (uintptr_t) __builtin_return_address(0)); }
static uintptr_t shim_rb_find_site(const struct mach_header* mh)
{
	unsigned long size = 0;
	const uint8_t* text = getsegmentdata((const struct mach_header_64*) mh, "__TEXT", &size);
	static const char msg[] = "Ignoring suspend because this process is simulated and has background audio";
	const uint8_t* str = text ? memmem(text, size, msg, sizeof msg - 1) : NULL;
	if (!str)
		return 0;
	while (str > text && str[-1])
		str--;   // the format string starts with "%{public}@ "
	const uint32_t* code = (const uint32_t*) text;
	for (unsigned long i = 1; i < size / 4; i++) {
		uint32_t add = code[i], adrp = code[i - 1];
		if ((add & 0xffc00000) != 0x91000000 || (adrp & 0x9f000000) != 0x90000000)
			continue;
		int64_t pg = ((int64_t) ((((adrp >> 5) & 0x7ffff) << 2) | ((adrp >> 29) & 3)) << 43) >> 31;
		uintptr_t target = (((uintptr_t) &code[i - 1]) & ~(uintptr_t) 0xfff) + pg + ((add >> 10) & 0xfff);
		if (target != (uintptr_t) str)
			continue;
		// back to "bl objc_msgSend; cbz w0" (the log-enabled checks are "bl; bl _OUTLINED; cbz w0")
		for (unsigned long j = i - 1; j > 1 && j + 24 > i; j--)
			if ((code[j] & 0xff00001f) == 0x34000000 && (code[j - 1] & 0xfc000000) == 0x94000000 &&
			    (code[j - 2] & 0xfc000000) != 0x94000000)
				return (uintptr_t) &code[j];
	}
	return 0;
}
static void shim_rb_added(const struct mach_header* mh, intptr_t slide)
{
	Dl_info di;
	if (shim_rb_site || !dladdr(mh, &di) || !strstr(di.dli_fname, "RunningBoard.framework/RunningBoard"))
		return;
	shim_rb_site = shim_rb_find_site(mh);
	if (!shim_rb_site) {
		shim_log("simshim: RunningBoard suspend site not found\n", 45);
		return;
	}
	static const char* cls[2] = { "RBBundleProperties", "RBLSBundleProperties" };
	static const IMP imp[2] = { (IMP) shim_rb_audio0, (IMP) shim_rb_audio1 };
	SEL sel = sel_registerName("supportsBackgroundAudio");
	for (int k = 0; k < 2; k++) {
		Class c = objc_getClass(cls[k]);
		unsigned n = 0;
		Method* ms = c ? class_copyMethodList(c, &n) : NULL;
		for (unsigned i = 0; i < n; i++)
			if (method_getName(ms[i]) == sel)
				shim_rb_audio_orig[k] = method_setImplementation(ms[i], imp[k]);
		free(ms);
	}
	char b[96]; int l = snprintf(b, sizeof b, "simshim: RunningBoard suspend site +0x%lx\n", (unsigned long) (shim_rb_site - (uintptr_t) mh)); shim_log(b, l);
}
__attribute__((constructor)) static void shim_rb_init(void)
{
	if (!strcmp(getprogname(), "runningboardd"))
		_dyld_register_func_for_add_image(shim_rb_added);
}

// x86Sim: the Metal stand-in (host/metalhostd). MTLSimDriver marks its connections to com.apple.metal.simulator[.<proc>]
// as sim-to-host (xpc_connection_enable_sim2host_4sim: messages packed in the host's macOS XPC format, for the
// Mac-side SimMetalHost). Our service, metalhostd, runs inside the simulator on the simulator's libxpc, which drops
// such messages (the handshake failed with an XPC error), so those connections stay plain simulator connections.
// The same holds for com.apple.IOSurface.Remote (host/iosurfaced) and com.apple.FileProvider.sim2host
// (host/fpsim2host), com.apple.CoreSimulator.NearbyInteraction (host/nisimhost) and com.apple.modelmanager.simulator
// (host/mmhost, which relays FoundationModels to a Mac itself). iOS 27 may call enable_sim2host before the connection's name is set (MTLSimDriver, possibly
// IOSurface.Remote); sim2host framing on such an unnamed connection hung its first sync message
// (MTLCreateSystemDefaultDevice against metalhostd), so unnamed connections stay simulator connections too. Host
// services that really are forwarded set their name first.
extern void xpc_connection_enable_sim2host_4sim(xpc_connection_t c);
static void shim_xpc_connection_enable_sim2host_4sim(xpc_connection_t c)
{
	const char* name = xpc_connection_get_name(c);
	static int logged;
	if (getenv("X86SIM_SIMSHIM_XPC_LOG") && logged < 32) {
		logged++;
		shim_logf("simshim: enable_sim2host name=%s\n", name ? name : "(null)");
	}
	if (!name || strncmp(name, "com.apple.metal.simulator", 25) == 0 || strcmp(name, "com.apple.IOSurface.Remote") == 0 ||
	    strcmp(name, "com.apple.FileProvider.sim2host") == 0 || strcmp(name, "com.apple.CoreSimulator.NearbyInteraction") == 0 ||
	    strcmp(name, "com.apple.modelmanager.simulator") == 0)
		return;
	SHIM_REAL(xpc_connection_enable_sim2host_4sim)(c);
}
DYLD_INTERPOSE(shim_xpc_connection_enable_sim2host_4sim, xpc_connection_enable_sim2host_4sim)

// x86Sim: diagnostics, opt-in. Apps get no log file from launchd here; if the Darling file
// /private/var/tmp/x86sim-stderr-progs (~/.darling/private/var/tmp/) lists a process name (comma-separated, e.g.
// "Preferences,Photos,Maps"), that process sends stderr, and its os_log (DT mode), to
// /private/var/tmp/x86sim-<name>.log. Off by default: DT mode also streams to diagnosticd (see X86SIM_NODT).
static void shim_quiet_os_log(void)
{
	// x86Sim: every process logs as in Apple's simulator: into its firehose buffer, which the runtime's logd drains into
	// the device's data/var/db/diagnostics and diagnosticd streams live (logd, logd_helper and diagnosticd are
	// the boot's MIN jobs on every platform). Readers: OSLogStore (tests/apps/sdkcov func:OSLog), `log stream` in the
	// phone, and testmanagerd's signpost listener: XCTApplicationLaunchMetric measures a launch from SpringBoard's
	// com.apple.FrontBoard / com.apple.app_launch_measurement AppLaunch intervals (begun in SpringBoard, ended in the
	// app), so with SpringBoard quiet it recorded nothing.
	// X86SIM_OS_LOG=off (the boot writes /private/var/tmp/x86sim-os-log-off; apps that RunningBoard starts don't
	// get our environment) brings back the old quiet mode: os_log off everywhere but in installed apps (and their
	// extensions: data/Containers/Bundle/Application/...). libtrace reads OS_ACTIVITY_MODE at its first log call,
	// after this constructor. (Before logd and diagnosticd were jobs, each message of a process with os_log on looked
	// up com.apple.diagnosticd: ~45,000 failed lookups in a few minutes, the reason for the quiet mode.)
	if (access("/private/var/tmp/x86sim-os-log-off", F_OK) != 0)
		return;
	char exe[1024];
	uint32_t exelen = sizeof exe;
	if (_NSGetExecutablePath(exe, &exelen) == 0 && strstr(exe, "/Containers/Bundle/Application/"))
		return;
	if (!getenv("OS_ACTIVITY_MODE") && !getenv("OS_ACTIVITY_DT_MODE"))
		setenv("OS_ACTIVITY_MODE", "disable", 1);
}

__attribute__((constructor)) static void shim_app_stderr_init(void)
{
	char buf[1024] = "";
	int lf = open("/private/var/tmp/x86sim-stderr-progs", O_RDONLY);
	ssize_t got = lf >= 0 ? read(lf, buf, sizeof buf - 1) : 0;
	if (lf >= 0)
		close(lf);
	buf[got > 0 ? got : 0] = 0;
	for (char* q = buf; *q; q++) if (*q == '\n' || *q == ' ') *q = ',';
	const char* p = getprogname();
	size_t n = strlen(p);
	for (const char* s = buf; *s; ) {
		const char* e = strchr(s, ',');
		size_t l = e ? (size_t) (e - s) : strlen(s);
		// x86Sim: "name+" also turns on info/debug messages (OS_ACTIVITY_MODE=debug)
		int dbg = l > 0 && s[l - 1] == '+';
		if (dbg) l--;
		if (l == n && !strncmp(s, p, n)) {
			// x86Sim: launchd jobs get OS_ACTIVITY_MODE=disable (mksimdevice), which also silences DT mode
			if (dbg) setenv("OS_ACTIVITY_MODE", "debug", 1);
			else if (getenv("OS_ACTIVITY_MODE") && !strcmp(getenv("OS_ACTIVITY_MODE"), "disable")) unsetenv("OS_ACTIVITY_MODE");
			char path[256];
			snprintf(path, sizeof path, "/private/var/tmp/x86sim-%s.log", p);
			int fd = open(path, O_WRONLY | O_CREAT | O_APPEND, 0644);
			if (fd >= 0) { dup2(fd, 2); close(fd); setenv("OS_ACTIVITY_DT_MODE", "1", 1); }
			break;
		}
		if (!e)
			break;
		s = e + 1;
	}
	shim_quiet_os_log();
}


// x86Sim (agents): host/simax, the accessibility reader agents read the screen through (x86sim snapshot, the MCP
// server's snapshot / tap tools), runs in every process with UIKit: apps, SpringBoard, view services. It links UIKit
// and WebKit, so it is not inserted everywhere: processes that have UIKitCore at launch dlopen it here
// (X86SIM_AX_DYLIB, set by mksimdevice; X86SIM_AX_OFF=1 turns it off).
static void shim_ax_load(void* ax)
{
	if (!dlopen((const char*) ax, RTLD_NOW | RTLD_LOCAL)) {
		char b[512]; int k = snprintf(b, sizeof b, "simshim: simax: %s\n", dlerror() ?: "dlopen failed"); shim_log(b, k);
	}
}

static int shim_is_uikitcore(const char* n)
{
	size_t l = n ? strlen(n) : 0;
	return l >= 10 && !strcmp(n + l - 10, "/UIKitCore");
}

// UIKit loaded after launch: a Unity app's executable links no UIKit; its main() loads UnityFramework, which does.
// dlopen is not allowed inside dyld's add-image callback, so it waits for the main queue (UIApplicationMain's run loop);
// simax then starts itself in the running app.
static void shim_ax_added(const struct mach_header* mh, intptr_t slide)
{
	static int queued;
	Dl_info di;
	(void) slide;
	if (queued || !dladdr(mh, &di) || !shim_is_uikitcore(di.dli_fname))
		return;
	queued = 1;
	dispatch_async_f(dispatch_get_main_queue(), (void*) getenv("X86SIM_AX_DYLIB"), shim_ax_load);
}

__attribute__((constructor)) static void shim_ax_init(void)
{
	const char* ax = getenv("X86SIM_AX_DYLIB");
	if (!ax || !*ax || getenv("X86SIM_AX_OFF"))
		return;
	for (uint32_t i = 0; i < _dyld_image_count(); i++) {
		if (shim_is_uikitcore(_dyld_get_image_name(i))) {
			shim_ax_load((void*) ax);
			return;
		}
	}
	_dyld_register_func_for_add_image(shim_ax_added);
}

// x86Sim: libraries mksimdevice names, each with its device feature (off by default), for third-party apps
// (executables under .../Containers/Bundle/Application/, as simnet), the code developers test; system processes keep
// Apple's simulator behaviour. Each is dlopened once the image it works with is loaded: at launch (a UIKit app has
// UIKitCore, and CoreMotion, which UIKitCore links), or right after the dlopen that brought it (a Unity app's
// UnityFramework; shim_metal_dlopen).
//   - libsimmotion (X86SIM_MOTION_DYLIB, feature "motion", with CoreMotion; apps and their extensions): CoreMotion's
//     sensors (`x86sim motion`, host/simmotion, docs/protocols/MOTION.md). Apple's simulator CoreMotion answers every
//     CMMotionManager call with "not available" (simmotion.m says why).
//   - libsimbg (X86SIM_BG_DYLIB, feature "bgtask", with UIKit; apps, not their extensions, which BackgroundTasks
//     refuses): BGTaskScheduler tasks and content-available pushes on demand (`x86sim bgtask`, `x86sim push`,
//     host/simbg, docs/protocols/BGTASK.md), which Apple's simulator never delivers (simbg.m says why).
//   - libsimcam (X86SIM_CAMERA_DYLIB, feature "camera", with CMCapture, which AVFoundation's capture classes load; apps
//     and their extensions): a virtual camera (`x86sim camera`, host/simcam). Apple's simulator CMCapture lists no
//     capture device and its capture session never runs (simcam.m says why).
static struct shim_applib {
	const char *env, *image, *name;
	int no_extensions, wanted, loaded;
} shim_applibs[] = {
	{ "X86SIM_MOTION_DYLIB", "/CoreMotion.framework/CoreMotion", "simmotion", 0, -1, 0 },
	{ "X86SIM_BG_DYLIB", "/UIKitCore", "simbg", 1, -1, 0 },
	{ "X86SIM_CAMERA_DYLIB", "/CMCapture", "simcam", 0, -1, 0 },
};

static int shim_has_image(const char* suffix)
{
	size_t s = strlen(suffix);
	for (uint32_t i = 0; i < _dyld_image_count(); i++) {
		const char* n = _dyld_get_image_name(i);
		size_t l = n ? strlen(n) : 0;
		if (l >= s && !strcmp(n + l - s, suffix))
			return 1;
	}
	return 0;
}

static void shim_applibs_load(void)
{
	for (size_t i = 0; i < sizeof shim_applibs / sizeof *shim_applibs; i++) {
		struct shim_applib* a = &shim_applibs[i];
		if (a->wanted < 0) {
			const char* lib = getenv(a->env);
			char exe[1024];
			uint32_t exelen = sizeof exe;
			a->wanted = lib && *lib && _NSGetExecutablePath(exe, &exelen) == 0 && strstr(exe, "/Containers/Bundle/Application/") &&
				!(a->no_extensions && strstr(exe, ".appex/"));
		}
		if (!a->wanted || __atomic_load_n(&a->loaded, __ATOMIC_ACQUIRE) || !shim_has_image(a->image) ||
		    __atomic_exchange_n(&a->loaded, 1, __ATOMIC_ACQ_REL))
			continue;
		if (!dlopen(getenv(a->env), RTLD_NOW | RTLD_LOCAL)) {
			char b[512];
			int k = snprintf(b, sizeof b, "simshim: %s: %s\n", a->name, dlerror() ?: "dlopen failed");
			shim_log(b, k);
		}
	}
}

__attribute__((constructor)) static void shim_applibs_init(void)
{
	shim_applibs_load();
}

// x86Sim (Web Inspector): webinspectord's debugger socket. The job (com.apple.webinspectord) declares a launchd socket
// (SecureSocketWithKey RWI_LISTEN_SOCKET, the socket Safari's Develop menu connects to on a Mac). launchd_sim binds it in
// a mkdtemp directory of the device's /private/var/tmp, which on the host is longer than a sun_path: Darling truncates it
// (com.apple.launchd.XXXXXXXXXX/com.apple.t, the same for every such socket of a job), and launchd_sim refuses
// SockPathName. mksimdevice drops the Sockets entry and sets X86SIM_RWI_SOCKET, a short path in the host's
// /run/user/<uid> (/Volumes/SystemRoot/run/user/... inside), and this binds the listener there instead of asking launchd:
// -[_RWITCPServer _listenOnLaunchdProvidedSocket:] is launch_activate_socket(name), the first fd into _listenSocket,
// then _createListenDispatchSource (WebInspector.framework, iOS 27.2). The launcher's RWI client
// (tools/launcher/core/src/rwi.rs) connects to it from the host.
static BOOL (*shim_rwi_listen_orig)(id, SEL, const char*);
static BOOL shim_rwi_listen(id self, SEL sel, const char* name)
{
	const char* path = getenv("X86SIM_RWI_SOCKET");
	Ivar iv = class_getInstanceVariable(object_getClass(self), "_listenSocket");
	if (!path || !*path || !iv || strlen(path) >= sizeof(((struct sockaddr_un*) 0)->sun_path))
		return shim_rwi_listen_orig(self, sel, name);
	char b[300];
	int s = socket(AF_UNIX, SOCK_STREAM, 0), k;
	struct sockaddr_un a;
	memset(&a, 0, sizeof a);
	a.sun_family = AF_UNIX;
	strlcpy(a.sun_path, path, sizeof a.sun_path);
	unlink(path);
	if (s < 0 || bind(s, (struct sockaddr*) &a, sizeof a) < 0 || listen(s, 16) < 0) {
		k = snprintf(b, sizeof b, "simshim: webinspectord socket %s: %s\n", path, strerror(errno));
		shim_log(b, k);
		if (s >= 0)
			close(s);
		return NO;
	}
	chmod(path, 0600);
	fcntl(s, F_SETFD, FD_CLOEXEC);
	*(int*) ((char*) (void*) self + ivar_getOffset(iv)) = s;
	k = snprintf(b, sizeof b, "simshim: webinspectord listens on %s (for %s)\n", path, name ? name : "?");
	shim_log(b, k);
	return ((BOOL (*)(id, SEL)) objc_msgSend)(self, sel_registerName("_createListenDispatchSource"));
}
static void shim_rwi_added(const struct mach_header* mh, intptr_t slide)
{
	static bool done;
	if (done)
		return;
	Class c = objc_getClass("_RWITCPServer");
	Method m = c ? class_getInstanceMethod(c, sel_registerName("_listenOnLaunchdProvidedSocket:")) : NULL;
	if (!m)
		return;
	done = true;
	shim_rwi_listen_orig = (BOOL (*)(id, SEL, const char*)) method_setImplementation(m, (IMP) shim_rwi_listen);
	shim_log("simshim: hooked _RWITCPServer _listenOnLaunchdProvidedSocket:\n", 62);
}
__attribute__((constructor)) static void shim_rwi_init(void)
{
	if (getenv("X86SIM_RWI_SOCKET"))
		_dyld_register_func_for_add_image(shim_rwi_added);
}
