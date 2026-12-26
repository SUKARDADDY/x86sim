// x86Sim: what libsimshim does in every program of a device that is not about Darling: its own log lines (shim_log),
// and loading x86Sim's libraries into the processes that want them: libsimax into those with UIKit, the per-feature
// ones into third-party apps. simshim.c includes it; a retail device's libsimshim (Apple's firmware under iDroid's
// ikernel, which inserts it into every program: core retail/guest.rs) is this file alone.
#include "simshim_log.h"
#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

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

// The executable's path when this process is a third-party app or one of its extensions, else NULL: those are the
// code developers test, where x86Sim's per-app parts load; system processes keep Apple's behaviour. Their executables
// are in a container of Bundle/Application: a simulator's data/Containers/..., a real iOS's /private/var/containers/...
const char* shim_app_exe(void)
{
	static char exe[1024];
	static int known; // 1: an app, 2: not
	if (!known) {
		uint32_t n = sizeof exe;
		known = _NSGetExecutablePath(exe, &n) == 0 && strcasestr(exe, "/containers/Bundle/Application/") ? 1 : 2;
	}
	return known == 1 ? exe : NULL;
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
// (shim_app_exe, as simnet). Each is dlopened once the image it works with is loaded: at launch (a UIKit app has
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
			const char *lib = getenv(a->env), *exe = shim_app_exe();
			a->wanted = lib && *lib && exe && !(a->no_extensions && strstr(exe, ".appex/"));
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
