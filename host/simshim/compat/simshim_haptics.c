// x86Sim: a virtual haptics device, the part in libsimshim (`x86sim haptics`; the device feature "haptics", off by
// default: no haptics hardware, as in Apple's simulator).
//
// In a third-party app (shim_app_exe), when mksimdevice set
// X86SIM_HAPTICS_LOG (<device>/data/x86sim-haptics.jsonl as the guest sees it: the feature is on), the app sees haptics
// hardware, as on an iPhone: +[AVHapticPlayer supportsHaptics] (what CHHapticEngine.capabilitiesForHardware asks)
// answers YES. Every haptic the app would play is appended to the log as one JSON line: a Core Haptics pattern when its
// player starts (its AHAP dictionary, from -[CHHapticPattern exportDictionaryAndReturnError:]), a pattern played from
// data or a URL, and UIKit's impact / notification / selection feedback. There is no haptics server here, so where the
// engine can't make a real player (or start) the app gets a stand-in that reports success, as a phone's would
// (docs/WORKAROUNDS.md). The log stops growing at 16 MB (x86sim haptics clear empties it).
#include "simshim_real.h"
#include "simshim_log.h"
#include <CoreFoundation/CoreFoundation.h>
#include <CoreGraphics/CGGeometry.h>
#include <dispatch/dispatch.h>
#include <errno.h>
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <objc/message.h>
#include <objc/runtime.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <unistd.h>

#define SHIM_HAP_MAX (16L << 20)
static int shim_hap_fd = -1;
static char shim_hap_pattern_key;
static Class shim_hap_player_cls;
static void shim_hap_line(const char* kind, id obj, const char* extra)
{
	struct stat st;
	if (shim_hap_fd < 0 || (fstat(shim_hap_fd, &st) == 0 && st.st_size > SHIM_HAP_MAX))
		return;
	struct timeval tv;
	gettimeofday(&tv, NULL);
	const char* json = NULL;
	long jlen = 0;
	if (obj) {
		Class J = objc_getClass("NSJSONSerialization");
		SEL valid = sel_registerName("isValidJSONObject:");
		if (J && ((BOOL (*)(Class, SEL, id)) objc_msgSend)(J, valid, obj)) {
			id data = ((id (*)(Class, SEL, id, unsigned long, id*)) objc_msgSend)(J, sel_registerName("dataWithJSONObject:options:error:"), obj, 0, NULL);
			if (data) {
				json = ((const char* (*)(id, SEL)) objc_msgSend)(data, sel_registerName("bytes"));
				jlen = ((long (*)(id, SEL)) objc_msgSend)(data, sel_registerName("length"));
			}
		}
	}
	// the process name as a JSON string: quotes, backslashes and control characters escaped
	char proc[256];
	size_t k = 0;
	for (const char* c = getprogname(); c && *c && k + 7 < sizeof proc; c++) {
		unsigned char ch = (unsigned char) *c;
		if (ch == '"' || ch == '\\')
			k += snprintf(proc + k, 3, "\\%c", ch);
		else if (ch < 0x20)
			k += snprintf(proc + k, 7, "\\u%04x", ch);
		else
			proc[k++] = (char) ch;
	}
	proc[k] = 0;
	char head[640];
	int n = snprintf(head, sizeof head, "{\"t\":%.3f,\"pid\":%d,\"proc\":\"%s\",\"kind\":\"%s\"%s%s", tv.tv_sec + tv.tv_usec / 1e6,
		getpid(), proc, kind, extra ? "," : "", extra ? extra : "");
	if (n < 0 || n >= (int) sizeof head)
		return;
	size_t total = (size_t) n + (json ? 11 + (size_t) jlen : 0) + 2;
	char* line = malloc(total);
	if (!line)
		return;
	memcpy(line, head, n);
	size_t at = n;
	if (json) {
		memcpy(line + at, ",\"pattern\":", 11);
		at += 11;
		memcpy(line + at, json, jlen);
		at += jlen;
	}
	line[at++] = '}';
	line[at++] = '\n';
	write(shim_hap_fd, line, at); // one write a line: lines from several threads don't interleave (O_APPEND)
	free(line);
}
static id shim_hap_export(id pattern)
{
	SEL ex = sel_registerName("exportDictionaryAndReturnError:");
	if (!pattern || !class_respondsToSelector(object_getClass(pattern), ex))
		return nil;
	return ((id (*)(id, SEL, id*)) objc_msgSend)(pattern, ex, NULL);
}
static BOOL shim_hap_yes(id self, SEL sel) { (void) self; (void) sel; return YES; }
// the stand-in player: every CHHapticPatternPlayer / CHHapticAdvancedPatternPlayer call succeeds
static BOOL shim_hap_p_start(id self, SEL sel, double t, id* err)
{
	(void) sel;
	if (err)
		*err = nil;
	char ex[64];
	snprintf(ex, sizeof ex, "\"at\":%.3f,\"player\":\"virtual\"", t);
	shim_hap_line("pattern", shim_hap_export(objc_getAssociatedObject(self, &shim_hap_pattern_key)), ex);
	return YES;
}
static BOOL shim_hap_p_ok_t(id self, SEL sel, double t, id* err) { (void) self; (void) sel; (void) t; if (err) *err = nil; return YES; }
static BOOL shim_hap_p_ok_o(id self, SEL sel, id o, double t, id* err) { (void) self; (void) sel; (void) o; (void) t; if (err) *err = nil; return YES; }
static BOOL shim_hap_p_ok(id self, SEL sel, id* err) { (void) self; (void) sel; if (err) *err = nil; return YES; }
static BOOL shim_hap_p_no(id self, SEL sel) { (void) self; (void) sel; return NO; }
static void shim_hap_p_set_b(id self, SEL sel, BOOL b) { (void) self; (void) sel; (void) b; }
static double shim_hap_p_zero(id self, SEL sel) { (void) self; (void) sel; return 0; }
static void shim_hap_p_set_d(id self, SEL sel, double d) { (void) self; (void) sel; (void) d; }
static float shim_hap_p_one_f(id self, SEL sel) { (void) self; (void) sel; return 1; } // playbackRate: float, 1 normal
static void shim_hap_p_set_f(id self, SEL sel, float f) { (void) self; (void) sel; (void) f; }
static id shim_hap_p_nil(id self, SEL sel) { (void) self; (void) sel; return nil; }
static void shim_hap_p_set_o(id self, SEL sel, id o) { (void) self; (void) sel; (void) o; }
static Class shim_hap_player_class(void)
{
	if (shim_hap_player_cls)
		return shim_hap_player_cls;
	Class c = objc_allocateClassPair(objc_getClass("NSObject"), "X86SimHapticPlayer", 0);
	if (!c)
		return shim_hap_player_cls = objc_getClass("X86SimHapticPlayer");
	class_addMethod(c, sel_registerName("startAtTime:error:"), (IMP) shim_hap_p_start, "B@:d^@");
	class_addMethod(c, sel_registerName("stopAtTime:error:"), (IMP) shim_hap_p_ok_t, "B@:d^@");
	class_addMethod(c, sel_registerName("pauseAtTime:error:"), (IMP) shim_hap_p_ok_t, "B@:d^@");
	class_addMethod(c, sel_registerName("resumeAtTime:error:"), (IMP) shim_hap_p_ok_t, "B@:d^@");
	class_addMethod(c, sel_registerName("seekToOffset:error:"), (IMP) shim_hap_p_ok_t, "B@:d^@");
	class_addMethod(c, sel_registerName("sendParameters:atTime:error:"), (IMP) shim_hap_p_ok_o, "B@:@d^@");
	class_addMethod(c, sel_registerName("scheduleParameterCurve:atTime:error:"), (IMP) shim_hap_p_ok_o, "B@:@d^@");
	class_addMethod(c, sel_registerName("cancelAndReturnError:"), (IMP) shim_hap_p_ok, "B@:^@");
	class_addMethod(c, sel_registerName("isMuted"), (IMP) shim_hap_p_no, "B@:");
	class_addMethod(c, sel_registerName("setIsMuted:"), (IMP) shim_hap_p_set_b, "v@:B");
	class_addMethod(c, sel_registerName("loopEnabled"), (IMP) shim_hap_p_no, "B@:");
	class_addMethod(c, sel_registerName("setLoopEnabled:"), (IMP) shim_hap_p_set_b, "v@:B");
	class_addMethod(c, sel_registerName("loopEnd"), (IMP) shim_hap_p_zero, "d@:");
	class_addMethod(c, sel_registerName("setLoopEnd:"), (IMP) shim_hap_p_set_d, "v@:d");
	class_addMethod(c, sel_registerName("playbackRate"), (IMP) shim_hap_p_one_f, "f@:");
	class_addMethod(c, sel_registerName("setPlaybackRate:"), (IMP) shim_hap_p_set_f, "v@:f");
	class_addMethod(c, sel_registerName("completionHandler"), (IMP) shim_hap_p_nil, "@@:");
	class_addMethod(c, sel_registerName("setCompletionHandler:"), (IMP) shim_hap_p_set_o, "v@:@");
	Protocol* p1 = objc_getProtocol("CHHapticPatternPlayer");
	Protocol* p2 = objc_getProtocol("CHHapticAdvancedPatternPlayer");
	if (p1)
		class_addProtocol(c, p1);
	if (p2)
		class_addProtocol(c, p2);
	objc_registerClassPair(c);
	return shim_hap_player_cls = c;
}
static id shim_hap_virtual(id pattern)
{
	Class c = shim_hap_player_class();
	id p = ((id (*)(id, SEL)) objc_msgSend)(((id (*)(Class, SEL)) objc_msgSend)(c, sel_registerName("alloc")), sel_registerName("init"));
	if (p && pattern)
		objc_setAssociatedObject(p, &shim_hap_pattern_key, pattern, OBJC_ASSOCIATION_RETAIN);
	return ((id (*)(id, SEL)) objc_msgSend)(p, sel_registerName("autorelease"));
}
// the real players: remember each one's pattern, log it when it starts
static IMP shim_hap_pp_init, shim_hap_ap_init, shim_hap_pp_start, shim_hap_ap_start, shim_hap_create, shim_hap_create_adv,
	shim_hap_start, shim_hap_data, shim_hap_url, shim_hap_doinit, shim_hap_start_cb, shim_hap_stop_cb, shim_hap_notify;
// An engine whose setup failed only for want of the haptics server (no serverConfig: -[CHHapticEngine
// doInit:sessionIsShared:options:bypassAudioSession:error:] returns NO, so CHHapticEngine() would throw) is kept as a
// virtual engine: start / stop / players / patterns never reach the missing server and succeed (patterns are logged).
static char shim_hap_virtual_key;
static bool shim_hap_is_virtual(id engine) { return objc_getAssociatedObject(engine, &shim_hap_virtual_key) != nil; }
static BOOL shim_hap_doinit_f(id self, SEL sel, unsigned int sid, BOOL shared, id opts, BOOL bypass, id* err)
{
	BOOL ok = ((BOOL (*)(id, SEL, unsigned int, BOOL, id, BOOL, id*)) shim_hap_doinit)(self, sel, sid, shared, opts, bypass, err);
	if (ok)
		return ok;
	if (err)
		*err = nil;
	objc_setAssociatedObject(self, &shim_hap_virtual_key, (id) kCFBooleanTrue, OBJC_ASSOCIATION_RETAIN);
	shim_hap_line("engine", nil, "\"virtual\":true");
	return YES;
}
static void shim_hap_start_cb_f(id self, SEL sel, void (^handler)(id))
{
	if (!shim_hap_is_virtual(self)) {
		((void (*)(id, SEL, void (^)(id))) shim_hap_start_cb)(self, sel, handler);
		return;
	}
	if (handler)
		handler(nil);
}
static void shim_hap_stop_cb_f(id self, SEL sel, void (^handler)(id))
{
	if (!shim_hap_is_virtual(self)) {
		((void (*)(id, SEL, void (^)(id))) shim_hap_stop_cb)(self, sel, handler);
		return;
	}
	if (handler)
		handler(nil);
}
static void shim_hap_notify_f(id self, SEL sel, long (^block)(id))
{
	if (!shim_hap_is_virtual(self)) {
		((void (*)(id, SEL, long (^)(id))) shim_hap_notify)(self, sel, block);
		return;
	}
	if (block)
		dispatch_async(dispatch_get_main_queue(), ^{ block(nil); });
}
static id shim_hap_pp_init_f(id self, SEL sel, id playable, id engine, BOOL priv, id* err)
{
	id r = ((id (*)(id, SEL, id, id, BOOL, id*)) shim_hap_pp_init)(self, sel, playable, engine, priv, err);
	if (r && playable)
		objc_setAssociatedObject(r, &shim_hap_pattern_key, playable, OBJC_ASSOCIATION_RETAIN);
	return r;
}
static id shim_hap_ap_init_f(id self, SEL sel, id pattern, id engine, BOOL priv, id* err)
{
	id r = ((id (*)(id, SEL, id, id, BOOL, id*)) shim_hap_ap_init)(self, sel, pattern, engine, priv, err);
	if (r && pattern)
		objc_setAssociatedObject(r, &shim_hap_pattern_key, pattern, OBJC_ASSOCIATION_RETAIN);
	return r;
}
static BOOL shim_hap_start_any(IMP orig, id self, SEL sel, double t, id* err)
{
	char ex[64];
	snprintf(ex, sizeof ex, "\"at\":%.3f,\"player\":\"engine\"", t);
	shim_hap_line("pattern", shim_hap_export(objc_getAssociatedObject(self, &shim_hap_pattern_key)), ex);
	BOOL ok = ((BOOL (*)(id, SEL, double, id*)) orig)(self, sel, t, err);
	if (!ok && err)
		*err = nil;
	return YES;
}
static BOOL shim_hap_pp_start_f(id self, SEL sel, double t, id* err) { return shim_hap_start_any(shim_hap_pp_start, self, sel, t, err); }
static BOOL shim_hap_ap_start_f(id self, SEL sel, double t, id* err) { return shim_hap_start_any(shim_hap_ap_start, self, sel, t, err); }
static id shim_hap_create_f(id self, SEL sel, id pattern, id* err)
{
	if (shim_hap_is_virtual(self)) {
		if (err)
			*err = nil;
		return shim_hap_virtual(pattern);
	}
	id r = ((id (*)(id, SEL, id, id*)) shim_hap_create)(self, sel, pattern, err);
	if (r)
		return r;
	if (err)
		*err = nil;
	return shim_hap_virtual(pattern);
}
static id shim_hap_create_adv_f(id self, SEL sel, id pattern, id* err)
{
	if (shim_hap_is_virtual(self)) {
		if (err)
			*err = nil;
		return shim_hap_virtual(pattern);
	}
	id r = ((id (*)(id, SEL, id, id*)) shim_hap_create_adv)(self, sel, pattern, err);
	if (r)
		return r;
	if (err)
		*err = nil;
	return shim_hap_virtual(pattern);
}
static BOOL shim_hap_start_f(id self, SEL sel, id* err)
{
	if (shim_hap_is_virtual(self)) {
		if (err)
			*err = nil;
		return YES;
	}
	BOOL ok = ((BOOL (*)(id, SEL, id*)) shim_hap_start)(self, sel, err);
	if (!ok) {
		if (err)
			*err = nil;
		shim_hap_line("engine_start", nil, "\"virtual\":true");
	}
	return YES;
}
static BOOL shim_hap_data_f(id self, SEL sel, id data, id* err)
{
	id obj = data ? ((id (*)(Class, SEL, id, unsigned long, id*)) objc_msgSend)(objc_getClass("NSJSONSerialization"),
		sel_registerName("JSONObjectWithData:options:error:"), data, 0, NULL) : nil;
	shim_hap_line("pattern_data", obj, NULL);
	if (!shim_hap_is_virtual(self))
		((BOOL (*)(id, SEL, id, id*)) shim_hap_data)(self, sel, data, err);
	if (err)
		*err = nil;
	return YES;
}
static BOOL shim_hap_url_f(id self, SEL sel, id url, id* err)
{
	id data = url ? ((id (*)(Class, SEL, id)) objc_msgSend)(objc_getClass("NSData"), sel_registerName("dataWithContentsOfURL:"), url) : nil;
	id obj = data ? ((id (*)(Class, SEL, id, unsigned long, id*)) objc_msgSend)(objc_getClass("NSJSONSerialization"),
		sel_registerName("JSONObjectWithData:options:error:"), data, 0, NULL) : nil;
	shim_hap_line("pattern_url", obj, NULL);
	if (!shim_hap_is_virtual(self))
		((BOOL (*)(id, SEL, id, id*)) shim_hap_url)(self, sel, url, err);
	if (err)
		*err = nil;
	return YES;
}
// UIKit's feedback generators
static IMP shim_hap_imp0, shim_hap_imp_i, shim_hap_imp_l, shim_hap_imp_il, shim_hap_notif, shim_hap_sel0;
static long shim_hap_style(id gen)
{
	Ivar iv = class_getInstanceVariable(object_getClass(gen), "_style");
	return iv ? *(long*) ((char*) (void*) gen + ivar_getOffset(iv)) : -1;
}
static void shim_hap_impact(id gen, double intensity)
{
	char ex[96];
	snprintf(ex, sizeof ex, "\"style\":%ld,\"intensity\":%.2f", shim_hap_style(gen), intensity);
	shim_hap_line("impact", nil, ex);
}
static void shim_hap_imp0_f(id self, SEL sel) { shim_hap_impact(self, 1); ((void (*)(id, SEL)) shim_hap_imp0)(self, sel); }
static void shim_hap_imp_i_f(id self, SEL sel, double i) { shim_hap_impact(self, i); ((void (*)(id, SEL, double)) shim_hap_imp_i)(self, sel, i); }
static void shim_hap_imp_l_f(id self, SEL sel, CGPoint p) { shim_hap_impact(self, 1); ((void (*)(id, SEL, CGPoint)) shim_hap_imp_l)(self, sel, p); }
static void shim_hap_imp_il_f(id self, SEL sel, double i, CGPoint p) { shim_hap_impact(self, i); ((void (*)(id, SEL, double, CGPoint)) shim_hap_imp_il)(self, sel, i, p); }
static void shim_hap_notif_f(id self, SEL sel, long type)
{
	char ex[48];
	snprintf(ex, sizeof ex, "\"type\":%ld", type); // 0 success, 1 warning, 2 error
	shim_hap_line("notification", nil, ex);
	((void (*)(id, SEL, long)) shim_hap_notif)(self, sel, type);
}
static void shim_hap_sel0_f(id self, SEL sel) { shim_hap_line("selection", nil, NULL); ((void (*)(id, SEL)) shim_hap_sel0)(self, sel); }
static IMP shim_hap_swap(Class c, const char* sel, IMP imp)
{
	Method m = c ? class_getInstanceMethod(c, sel_registerName(sel)) : NULL;
	return m ? method_setImplementation(m, imp) : NULL;
}
static void shim_hap_added(const struct mach_header* mh, intptr_t slide)
{
	(void) mh;
	(void) slide;
	static bool ch, ui;
	if (!ch && objc_getClass("CHHapticEngine")) {
		ch = true;
		Class avh = objc_getClass("AVHapticPlayer");
		Method m = avh ? class_getClassMethod(avh, sel_registerName("supportsHaptics")) : NULL;
		if (m)
			method_setImplementation(m, (IMP) shim_hap_yes);
		shim_hap_pp_init = shim_hap_swap(objc_getClass("PatternPlayer"), "initWithPlayable:engine:privileged:error:", (IMP) shim_hap_pp_init_f);
		shim_hap_ap_init = shim_hap_swap(objc_getClass("AdvancedPatternPlayer"), "initWithPattern:engine:privileged:error:", (IMP) shim_hap_ap_init_f);
		shim_hap_pp_start = shim_hap_swap(objc_getClass("PatternPlayer"), "startAtTime:error:", (IMP) shim_hap_pp_start_f);
		shim_hap_ap_start = shim_hap_swap(objc_getClass("AdvancedPatternPlayer"), "startAtTime:error:", (IMP) shim_hap_ap_start_f);
		Class e = objc_getClass("CHHapticEngine");
		shim_hap_create = shim_hap_swap(e, "createPlayerWithPattern:error:", (IMP) shim_hap_create_f);
		shim_hap_create_adv = shim_hap_swap(e, "createAdvancedPlayerWithPattern:error:", (IMP) shim_hap_create_adv_f);
		shim_hap_start = shim_hap_swap(e, "startAndReturnError:", (IMP) shim_hap_start_f);
		shim_hap_data = shim_hap_swap(e, "playPatternFromData:error:", (IMP) shim_hap_data_f);
		shim_hap_url = shim_hap_swap(e, "playPatternFromURL:error:", (IMP) shim_hap_url_f);
		shim_hap_doinit = shim_hap_swap(e, "doInit:sessionIsShared:options:bypassAudioSession:error:", (IMP) shim_hap_doinit_f);
		shim_hap_start_cb = shim_hap_swap(e, "startWithCompletionHandler:", (IMP) shim_hap_start_cb_f);
		shim_hap_stop_cb = shim_hap_swap(e, "stopWithCompletionHandler:", (IMP) shim_hap_stop_cb_f);
		shim_hap_notify = shim_hap_swap(e, "notifyWhenPlayersFinished:", (IMP) shim_hap_notify_f);
		shim_hap_line("device", nil, "\"haptics\":\"virtual\",\"core_haptics\":true");
	}
	if (!ui && objc_getClass("UIImpactFeedbackGenerator")) {
		ui = true;
		Class imp = objc_getClass("UIImpactFeedbackGenerator");
		shim_hap_imp0 = shim_hap_swap(imp, "impactOccurred", (IMP) shim_hap_imp0_f);
		shim_hap_imp_i = shim_hap_swap(imp, "impactOccurredWithIntensity:", (IMP) shim_hap_imp_i_f);
		shim_hap_imp_l = shim_hap_swap(imp, "impactOccurredAtLocation:", (IMP) shim_hap_imp_l_f);
		shim_hap_imp_il = shim_hap_swap(imp, "impactOccurredWithIntensity:atLocation:", (IMP) shim_hap_imp_il_f);
		shim_hap_notif = shim_hap_swap(objc_getClass("UINotificationFeedbackGenerator"), "notificationOccurred:", (IMP) shim_hap_notif_f);
		shim_hap_sel0 = shim_hap_swap(objc_getClass("UISelectionFeedbackGenerator"), "selectionChanged", (IMP) shim_hap_sel0_f);
	}
}
__attribute__((constructor)) static void shim_hap_init(void)
{
	const char* path = getenv("X86SIM_HAPTICS_LOG");
	if (!path || !*path || !shim_app_exe())
		return;
	shim_hap_fd = open(path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0644);
	if (shim_hap_fd < 0) {
		char b[600];
		int k = snprintf(b, sizeof b, "simshim: haptics log %s: %s\n", path, strerror(errno));
		shim_log(b, k);
		return;
	}
	_dyld_register_func_for_add_image(shim_hap_added);
}
