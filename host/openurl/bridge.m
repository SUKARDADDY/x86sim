// x86Sim: CoreSimulator's side of Apple's CoreSimulatorBridge (included by openurl.m). On a Mac, CoreSimulatorService
// asks the device's CoreSimulatorBridge (com.apple.CoreSimulator.host_support, a MIG subsystem from 1000) to launch,
// install, open URLs, ...; the requests are CoreSimulator.framework's host_support_mig_* client stubs (Xcode 27.2,
// CoreSimulator 1174.21). Here Apple's Bridge runs as the device's job (core mksimdevice.rs) and this is its
// client, for cli/libexec/simctl.py: a request {"cmd": "bridge", "routine": <name>, "strings": [...], "object": <JSON>,
// "ints": [...]} answers {"ok", "kr", "ints": [...], "objects": [...]} with the reply's archived objects as JSON.
//
// The wire (requests as the stubs build them, replies) is host/common/hswire.h's; an object is the NSKeyedArchiver secure
// archive CoreSimulatorUtilities' sim_securelyArchivedDataWithRootObject: makes.
#include <TargetConditionals.h>
#include "machcompat.h"   // host/common: mach_msg, bootstrap_look_up
#include "hswire.h"       // host/simbridge: the routines and their request layout, shared with x86Sim's own Bridge

static id jsonable(id o) {
	if (!o || o == (id)kCFNull) return [NSNull null];
	if ([o isKindOfClass:NSString.class] || [o isKindOfClass:NSNumber.class]) return o;
	if ([o isKindOfClass:NSDictionary.class]) {
		NSMutableDictionary* d = [NSMutableDictionary dictionary];
		for (id k in o) d[[k description]] = jsonable(o[k]);
		return d;
	}
	if ([o isKindOfClass:NSArray.class] || [o isKindOfClass:NSSet.class]) {
		NSMutableArray* a = [NSMutableArray array];
		for (id x in o) [a addObject:jsonable(x)];
		return a;
	}
	if ([o isKindOfClass:NSError.class]) {
		NSError* e = o;
		return @{ @"error_domain": e.domain, @"error_code": @(e.code), @"description": e.localizedDescription ?: @"",
			@"userInfo": jsonable(e.userInfo) };
	}
	if ([o isKindOfClass:NSURL.class]) return [o absoluteString];
	if ([o isKindOfClass:NSDate.class]) return @([(NSDate*)o timeIntervalSince1970]);
	if ([o isKindOfClass:NSData.class]) return [o base64EncodedStringWithOptions:0];
	return [o description];
}

static NSSet* archiveClasses(void) {
	return [NSSet setWithObjects:NSDictionary.class, NSArray.class, NSString.class, NSNumber.class, NSError.class, NSData.class,
		NSDate.class, NSURL.class, NSSet.class, NSNull.class, nil];
}

static NSDictionary* bridgeCall(NSDictionary* q) {
	id name = q[@"routine"];
	const hs_routine* r = [name isKindOfClass:NSString.class] ? hs_by_name([name UTF8String]) : NULL;
	if (!r) return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"no routine %@", q[@"routine"]] };
	mach_port_t port = MACH_PORT_NULL;
	kern_return_t kr = bootstrap_look_up(bootstrap_port, "com.apple.CoreSimulator.host_support", &port);
	if (kr) {
		// X86SIM_BRIDGE=none: the boot found neither (X86SIM_BRIDGE=apple without Apple's parts; else it picks x86Sim's own)
		const char* b = getenv("X86SIM_BRIDGE");
		return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"no CoreSimulatorBridge (look up: %d)%s", kr, b && !strcmp(b, "none") ?
			": X86SIM_BRIDGE=apple and Apple's simulator parts from Xcode are not set up (x86sim account download-xcode), "
			"or unset X86SIM_BRIDGE for x86Sim's own" : ""] };
	}
	const int has_obj = strchr(r->in, 'o') != NULL;
	NSData* arch = nil;
	if (has_obj) {
		NSError* e = nil;
		id obj = q[@"object"] ?: @{};
		arch = [NSKeyedArchiver archivedDataWithRootObject:obj requiringSecureCoding:YES error:&e];
		if (!arch) { mach_port_deallocate(mach_task_self(), port); return @{ @"ok": @NO, @"error": e.description ?: @"archive" }; }
	}
	// the request's arguments in order: "strings" for s, "ints" for i, q and d
	NSArray* strs = q[@"strings"] ?: @[];
	NSArray* nums = q[@"ints"] ?: @[];
	hs_args a = { .obj = arch.bytes, .obj_len = (uint32_t)arch.length };
	NSString* sv[2] = { nil, nil };
	int ni = 0;
	for (const char* f = r->in; *f; f++) {
		id n = ni < (int)nums.count ? nums[ni] : @0;
		if (*f == 's') { sv[a.ns] = a.ns < (int)strs.count ? [strs[a.ns] description] : @""; a.s[a.ns] = sv[a.ns].UTF8String; a.ns++; }
		else if (*f == 'i') { a.i[a.ni++] = [n intValue]; ni++; }
		else if (*f == 'q') { a.q = [n unsignedLongLongValue]; ni++; }
		else if (*f == 'd') { a.d[a.nd++] = [n doubleValue]; ni++; }
	}
	const size_t cap = 65536;   // the request, then the reply in the same buffer
	uint8_t* m = calloc(1, cap);
	const size_t size = hs_build_request(m, cap, r, MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE), &a);
	mach_port_t reply = mig_get_reply_port();
	mach_msg_header_t* h = (mach_msg_header_t*)m;
	h->msgh_remote_port = port;
	h->msgh_local_port = reply;
	const int timeout_ms = q[@"timeout"] ? [q[@"timeout"] intValue] * 1000 : 120000;
	kr = mach_msg(h, MACH_SEND_MSG | MACH_RCV_MSG | MACH_RCV_TIMEOUT, (mach_msg_size_t)size, (mach_msg_size_t)cap, reply, timeout_ms, MACH_PORT_NULL);
	if (kr != MACH_MSG_SUCCESS) {
		free(m);
		mach_port_deallocate(mach_task_self(), port);
		if (kr == MACH_RCV_TIMED_OUT) { mig_dealloc_reply_port(reply); return @{ @"ok": @NO, @"error": @"CoreSimulatorBridge did not answer" }; }
		return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"mach_msg 0x%x", kr] };
	}
	mach_port_deallocate(mach_task_self(), port);
	uint8_t* p = m;
	NSMutableDictionary* out = [@{ @"ok": @YES } mutableCopy];
	mach_msg_header_t* rh = (mach_msg_header_t*)p;
	out[@"reply_id"] = @(rh->msgh_id);
	if (!(rh->msgh_bits & MACH_MSGH_BITS_COMPLEX)) {
		out[@"kr"] = @(*(int32_t*)(p + 0x20));
		// a plain reply's value after RetCode: a u64 for 'q', a u32 for 'u'
		if (strchr(r->out, 'q') && rh->msgh_size >= 0x2c) out[@"ints"] = @[ @(*(uint64_t*)(p + 0x24)) ];
		else if (strchr(r->out, 'u') && rh->msgh_size >= 0x28) out[@"ints"] = @[ @(*(uint32_t*)(p + 0x24)) ];
		free(m);
		return out;
	}
	uint32_t nd = *(uint32_t*)(p + sizeof *rh);
	size_t ro = sizeof *rh + 4;
	NSMutableArray* objs = [NSMutableArray array];
	NSMutableArray* datas = [NSMutableArray array];
	for (uint32_t i = 0; i < nd; i++) {
		mach_msg_ool_descriptor_t* d = (mach_msg_ool_descriptor_t*)(p + ro);
		[datas addObject:d->size && d->address ? [NSData dataWithBytes:d->address length:d->size] : [NSData data]];
		if (d->address && d->size) vm_deallocate(mach_task_self(), (vm_address_t)d->address, d->size);
		ro += sizeof *d;
	}
	ro += 8;   // NDR
	NSMutableArray* ints = [NSMutableArray array];
	for (const char* f = r->out; *f; f++) if (*f == 'i') { [ints addObject:@(*(int32_t*)(p + ro))]; ro += 4; }
	for (NSData* d in datas) {
		id obj = nil;
		if (d.length) {
			NSError* e = nil;
			obj = [NSKeyedUnarchiver unarchivedObjectOfClasses:archiveClasses() fromData:d error:&e];
			if (!obj) obj = @{ @"undecodable": e.description ?: @"", @"bytes": @(d.length) };
		}
		[objs addObject:jsonable(obj)];
	}
	out[@"kr"] = @0;
	out[@"ints"] = ints;
	out[@"objects"] = objs;
	free(m);
	return out;
}

// ---- simctl's app commands on top of the Bridge (the requests x86sim-ctl simctl, x86sim test and the launcher send)

static NSString* bridgeError(NSDictionary* r) {
	if (![r[@"ok"] boolValue]) return r[@"error"] ?: @"CoreSimulatorBridge failed";
	if ([r[@"kr"] intValue]) return [NSString stringWithFormat:@"CoreSimulatorBridge: MIG error %@", r[@"kr"]];
	for (id o in r[@"objects"] ?: @[])
		if ([o isKindOfClass:NSDictionary.class] && o[@"error_domain"])
			return [NSString stringWithFormat:@"%@ (domain=%@, code=%@)", o[@"description"], o[@"error_domain"], o[@"error_code"]];
	return nil;
}
static NSDictionary* bridgeFail(NSDictionary* r) {
	NSMutableDictionary* f = [@{ @"ok": @NO, @"error": bridgeError(r) ?: @"?" } mutableCopy];
	for (id o in r[@"objects"] ?: @[]) if ([o isKindOfClass:NSDictionary.class] && o[@"error_domain"]) f[@"nserror"] = o;
	return f;
}

// an app's properties as the Bridge gives them (propertiesOfApplication / installedApps: URLs as strings), plus the
// paths x86Sim's callers read (Path, DataContainer, GroupContainers as paths) and Apple's own dictionary ("apple")
static NSString* filePath(id u) {
	if (![u isKindOfClass:NSString.class]) return nil;
	NSURL* url = [NSURL URLWithString:u];
	return url.isFileURL ? [url.path stringByStandardizingPath] : u;
}
static NSDictionary* bridgeApp(NSDictionary* a) {
	NSMutableDictionary* m = [a mutableCopy];
	if (a[@"DataContainer"]) m[@"DataContainer"] = filePath(a[@"DataContainer"]);
	if ([a[@"GroupContainers"] isKindOfClass:NSDictionary.class]) {
		NSMutableDictionary* g = [NSMutableDictionary dictionary];
		for (id k in a[@"GroupContainers"]) g[k] = filePath(a[@"GroupContainers"][k]) ?: a[@"GroupContainers"][k];
		m[@"GroupContainers"] = g;
	}
	if (!m[@"Path"] && a[@"Bundle"]) m[@"Path"] = filePath(a[@"Bundle"]);
	m[@"apple"] = a;
	return m;
}

static NSDictionary* bridgeContainer(NSString* bid) {
	NSDictionary* r = bridgeCall(@{ @"routine": @"app_info", @"strings": @[ bid ?: @"" ] });
	if (bridgeError(r)) return bridgeFail(r);
	NSDictionary* a = [r[@"objects"] firstObject];
	if (![a isKindOfClass:NSDictionary.class] || !a.count) return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"no app %@ installed", bid] };
	return @{ @"ok": @YES, @"app": bridgeApp(a) };
}

static NSDictionary* bridgeListApps(void) {
	NSDictionary* r = bridgeCall(@{ @"routine": @"list_apps" });
	if (bridgeError(r)) return bridgeFail(r);
	NSDictionary* all = [r[@"objects"] firstObject];
	NSMutableDictionary* out = [NSMutableDictionary dictionary];
	if ([all isKindOfClass:NSDictionary.class]) for (id k in all) out[k] = bridgeApp(all[k]);
	return @{ @"ok": @YES, @"apps": out };
}

static BOOL bridgeRunning(NSString* bid) {
	dlopen("/System/Library/PrivateFrameworks/RunningBoardServices.framework/RunningBoardServices", RTLD_NOW);
	id pred = MSG(id, id, SEL, id)(NSClassFromString(@"RBSProcessPredicate"), sel_getUid("predicateMatchingBundleIdentifier:"), bid);
	NSError* err = nil;
	return pred && MSG(id, id, SEL, id, NSError* __autoreleasing*)(NSClassFromString(@"RBSProcessHandle"), sel_getUid("handleForPredicate:error:"), pred, &err) != nil;
}

// simctl terminate: terminate_app. The answer waits until RunningBoard no longer has the process (up to 15 s), so a
// launch right after it starts a new one
// OPEN (visionOS): FrontBoard's terminate completion never reaches the Bridge here, and the Bridge stays blocked in its
// terminate handler: every request after it went unanswered. Until that is fixed, a visionOS terminate goes to
// RunningBoard directly (what the Bridge's FrontBoard call ends in), as x86Sim did before, and the Bridge is not asked.
// (x86Sim's own terminate, own.m, ends in it too when FrontBoard has not)
static NSDictionary* rbsTerminateApp(NSString* bid) {
	if (!bridgeRunning(bid)) return @{ @"ok": @NO, @"error": @"found nothing to terminate",
		@"nserror": @{ @"error_domain": NSPOSIXErrorDomain, @"error_code": @3,
			@"description": [NSString stringWithFormat:@"The request to terminate \"%@\" failed. found nothing to terminate", bid],
			@"userInfo": @{ @"NSLocalizedFailureReason": @"found nothing to terminate" } } };
	id pred = MSG(id, id, SEL, id)(NSClassFromString(@"RBSProcessPredicate"), sel_getUid("predicateMatchingBundleIdentifier:"), bid);
	id ctx = MSG(id, id, SEL, id)(MSG(id, id, SEL)(NSClassFromString(@"RBSTerminateContext"), sel_getUid("alloc")),
		sel_getUid("initWithExplanation:"), @"Termination requested by simulator host");
	MSG(void, id, SEL, long)(ctx, sel_getUid("setReportType:"), 0);
	MSG(void, id, SEL, long)(ctx, sel_getUid("setMaximumTerminationResistance:"), 40);
	id req = MSG(id, id, SEL, id, id)(MSG(id, id, SEL)(NSClassFromString(@"RBSTerminateRequest"), sel_getUid("alloc")),
		sel_getUid("initWithPredicate:context:"), pred, ctx);
	NSError* err = nil;
	BOOL ok = req && MSG(BOOL, id, SEL, NSError* __autoreleasing*)(req, sel_getUid("execute:"), &err);
	return ok ? @{ @"ok": @YES } : @{ @"ok": @NO, @"error": err.description ?: @"RBSTerminateRequest failed" };
}
static NSDictionary* bridgeTerminate(NSString* bid) {
#if TARGET_OS_VISION
	NSDictionary* v = rbsTerminateApp(bid);
	if (![v[@"ok"] boolValue]) return v;
	for (int i = 0; i < 750 && bridgeRunning(bid); i++) usleep(20000);
	return v;
#endif
	NSDictionary* r = bridgeCall(@{ @"routine": @"terminate_app", @"strings": @[ bid ?: @"" ] });
	if (bridgeError(r)) return bridgeFail(r);
	for (int i = 0; i < 750 && bridgeRunning(bid); i++) usleep(20000);
	return @{ @"ok": @YES };
}

// simctl launch: launch_app with SimDevice's options (arguments, environment, stdout / stderr paths in the device,
// wait_for_debugger, terminate_running_process); the reply's int is the pid
static NSDictionary* bridgeLaunch(NSDictionary* q) {
	NSString* bid = q[@"bundle"];
	NSMutableDictionary* o = [NSMutableDictionary dictionary];
	o[@"arguments"] = q[@"args"] ?: @[];
	o[@"environment"] = q[@"env"] ?: @{};
	if (q[@"stdout"]) o[@"stdout"] = devPath(q[@"stdout"]);
	if (q[@"stderr"]) o[@"stderr"] = devPath(q[@"stderr"]);
	BOOL waits = [q[@"waitForDebugger"] boolValue];
	if (waits) o[@"wait_for_debugger"] = @YES;
	// x86Sim: in the background (FrontBoard's activate-suspended launch): Xcode 27.2 starts a UI-test runner that way,
	// its scene created inactive and never shown (PineBoard: "[Create Inactive]", running-active-NotVisible), so the
	// app under test coming forward never snapshots it (tvOS's snapshot of a foreground scene fails, logged by the app)
	if ([q[@"suspended"] boolValue]) o[@"activate_suspended"] = @YES;
	// x86Sim: a URL the app is launched with (FrontBoard's PayloadURL, the Bridge's payload_url: an NSURL), as Xcode
	// launches the app for XCUIApplication.open(_:) (x86sim test's IDE session). Opened after a launch instead
	// (open_url), tvOS asks first ("Open in ...?") and the app gets nothing until someone answers
	if ([q[@"url"] isKindOfClass:NSString.class]) {
		NSURL* u = [NSURL URLWithString:q[@"url"]];
		if (!u) return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"not a URL: %@", q[@"url"]] };
		o[@"payload_url"] = u;
	}
#if TARGET_OS_VISION
	// (visionOS: the Bridge's own terminate of the running copy blocks it as its terminate_app does, above: every
	// request after it went unanswered, first of all the launch, x86sim test's hosted test apps among them; the
	// running copy is ended through RunningBoard first, then the Bridge launches)
	if ([q[@"terminate"] boolValue] && bridgeRunning(bid)) {
		rbsTerminateApp(bid);
		for (int i = 0; i < 750 && bridgeRunning(bid); i++) usleep(20000);
	}
#else
	if ([q[@"terminate"] boolValue]) o[@"terminate_running_process"] = @YES;
#endif
	NSDictionary* r = bridgeCall(@{ @"routine": @"launch_app", @"strings": @[ bid ?: @"" ], @"object": o, @"timeout": @(waits ? 5 : 60) });
	if (waits && ![r[@"ok"] boolValue]) return @{ @"ok": @YES, @"pid": @(-1), @"waiting": @YES };
	if (bridgeError(r)) return bridgeFail(r);
	return @{ @"ok": @YES, @"pid": [r[@"ints"] firstObject] ?: @(-1) };
}

// simctl push, as -[SimDevice sendPushNotificationForBundleID:jsonPayload:error:]: a payload with aps.content-available
// first launches the app suspended (activate_suspended), then send_push_notification {BundleID, Payload: the payload dictionary}
static NSDictionary* bridgePush(NSString* bid, NSDictionary* payload) {
	NSDictionary* aps = [payload isKindOfClass:NSDictionary.class] ? payload[@"aps"] : nil;
	if ([aps isKindOfClass:NSDictionary.class] && [aps[@"content-available"] isKindOfClass:NSNumber.class] && [aps[@"content-available"] boolValue])
		bridgeCall(@{ @"routine": @"launch_app", @"strings": @[ bid ?: @"" ], @"object": @{ @"activate_suspended": @YES } });
	NSDictionary* r = bridgeCall(@{ @"routine": @"send_push_notification", @"object": @{ @"BundleID": bid ?: @"", @"Payload": payload ?: @{} } });
	return bridgeError(r) ? bridgeFail(r) : @{ @"ok": @YES };
}

// install / uninstall: the log lines core apps.rs waits for
static void bridgeInstall(NSString* path) {
	NSString* bid = [[NSBundle bundleWithPath:path] bundleIdentifier];
	NSDictionary* r = bridgeCall(@{ @"routine": @"install_app", @"strings": @[ path ], @"object": @{}, @"timeout": @300 });
	NSString* e = bridgeError(r);
	saveApps();
	fprintf(logf_, "install %s (%s): %s\n", path.UTF8String, bid.UTF8String ?: "?", e ? [@"failed " stringByAppendingString:e].UTF8String : "ok");
	fflush(logf_);
}
static void bridgeUninstall(NSString* bid) {
	NSDictionary* r = bridgeCall(@{ @"routine": @"uninstall_app", @"strings": @[ bid ], @"object": @{}, @"timeout": @120 });
	NSString* e = bridgeError(r);
	saveApps();
	fprintf(logf_, "uninstall %s: %s %s\n", bid.UTF8String, e ? "failed" : "ok", e.UTF8String ?: "");
	fflush(logf_);
}
// simctl openurl: open_url (the request core simctl.rs open_url waits for)
static NSDictionary* bridgeOpenURL(NSString* u) {
	if (![u isKindOfClass:NSString.class] || ![NSURL URLWithString:u]) return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"not a URL: %@", u] };
	NSDictionary* r = bridgeCall(@{ @"routine": @"open_url", @"strings": @[ u ] });
	return bridgeError(r) ? bridgeFail(r) : @{ @"ok": @YES };
}
