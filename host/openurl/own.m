// x86Sim: simctl's app commands with x86Sim's own code inside the device (included by openurl.m, after bridge.m), for
// a phone without Apple's CoreSimulatorBridge (Xcode's parts not set up, or X86SIM_BRIDGE=own / 0: core
// applesim::bridge, decided at every boot; mksimdevice tells this job through its X86SIM_BRIDGE). It does what the
// Bridge does inside a Mac's device, through the same system services: FrontBoard (launch, open, terminate),
// RunningBoard, InstallCoordination (install / uninstall), LaunchServices (app lookups), UserNotifications (push).
// The answers are the Bridge path's (bridge.m), so core simctl.rs reads both the same way.
// (The code x86Sim ran before PR #116 moved simctl onto Apple's Bridge, brought back as the fallback.)

// X86SIM_BRIDGE: "own" = this file serves the app commands; "apple" (or unset) = Apple's CoreSimulatorBridge;
// "none" = neither (X86SIM_BRIDGE=apple without Apple's parts: the Bridge path fails, saying so)
static BOOL ownParts(void) {
	const char* b = getenv("X86SIM_BRIDGE");
	return b && !strcmp(b, "own");
}

// an NSError as the Bridge path answers it ("nserror": core simctl.rs check_bridge prints it as simctl does)
static NSDictionary* ownFail(NSString* what, NSError* err) {
	if (!err) return @{ @"ok": @NO, @"error": what };
	return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"%@: %@", what, err.localizedDescription ?: err.description],
		@"nserror": jsonable(err) };
}

// a request's field of the expected class, else nil (a request is JSON from the host: anything can come)
static id ownField(NSDictionary* q, NSString* key, Class c) {
	id v = q[key];
	return [v isKindOfClass:c] ? v : nil;
}

static NSString* ownAppForURL(NSURL* url) {
	id w = MSG(id, id, SEL)(NSClassFromString(@"LSApplicationWorkspace"), sel_getUid("defaultWorkspace"));
	NSArray* apps = MSG(id, id, SEL, id)(w, sel_getUid("applicationsAvailableForHandlingURLScheme:"), url.scheme);
	for (id proxy in apps) {
		NSString* bid = MSG(id, id, SEL)(proxy, sel_getUid("bundleIdentifier"));
		if ([bid isKindOfClass:NSString.class] && bid.length) return bid;
	}
	// web links: Safari, where there is one (no Safari on an Apple TV or a watch: LaunchServices' error 115 there)
#if !TARGET_OS_TV && !TARGET_OS_WATCH
	NSString* s = url.scheme.lowercaseString;
	if ([s isEqual:@"http"] || [s isEqual:@"https"]) return @"com.apple.mobilesafari";
#endif
	return nil;
}

// FrontBoard's open-application service (SpringBoard's; what lsd uses once it has picked the app). `d`: the
// FBSOpenApplicationOptions dictionary. Answer: {ok, pid} or the error.
static NSDictionary* ownOpenApp(NSString* bid, NSDictionary* d, int secs) {
	id svc = MSG(id, id, SEL)(NSClassFromString(@"FBSOpenApplicationService"), sel_getUid("serviceWithDefaultShellEndpoint"));
	id opts = MSG(id, id, SEL, id)(NSClassFromString(@"FBSOpenApplicationOptions"), sel_getUid("optionsWithDictionary:"), d);
	dispatch_semaphore_t done = dispatch_semaphore_create(0);
	__block NSDictionary* r = @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"FrontBoard did not answer in %d s", secs] };
	void (^completion)(id, NSError*) = ^(id process, NSError* err) {
		if (err) r = ownFail([NSString stringWithFormat:@"opening %@", bid], err);
		else {
			int pid = [process respondsToSelector:sel_getUid("pid")] ? MSG(int, id, SEL)(process, sel_getUid("pid")) : -1;
			r = @{ @"ok": @YES, @"pid": @(pid) };
		}
		dispatch_semaphore_signal(done);
	};
	MSG(void, id, SEL, id, id, id)(svc, sel_getUid("openApplication:withOptions:completion:"), bid, opts, completion);
	dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, (int64_t)secs * NSEC_PER_SEC));
	return r;
}

// arm64 under the JIT often needs >30 s for a cold app to finish FrontBoard's open handshake (Settings ~30 s
// tap-to-content): 120 s when X86SIM_ARCH=arm64, else 30 s
static int ownOpenSecs(void) {
	return (getenv("X86SIM_ARCH") && !strcmp(getenv("X86SIM_ARCH"), "arm64")) ? 120 : 30;
}

// simctl openurl: the app that claims the scheme, with the URL as the payload (FBSOpenApplicationOptionKeyPayloadURL,
// ...KeyUnlockDevice, ...KeyActivateSuspended)
static NSDictionary* ownOpenURL(NSString* u) {
	NSURL* url = [u isKindOfClass:NSString.class] ? [NSURL URLWithString:u] : nil;
	if (!url) return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"not a URL: %@", u] };
	NSString* bid = ownAppForURL(url);
	// (Apple's Bridge answers LaunchServices' error: LSApplicationWorkspaceErrorDomain 115)
	if (!bid) return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"no app handles the URL scheme %@", url.scheme],
		@"nserror": @{ @"error_domain": @"LSApplicationWorkspaceErrorDomain", @"error_code": @115,
			@"description": @"The operation couldn’t be completed. (LSApplicationWorkspaceErrorDomain error 115.)", @"userInfo": @{} } };
	NSDictionary* r = ownOpenApp(bid, @{ @"__UnlockDevice": @YES, @"__ActivateSuspended": @NO, @"__PayloadURL": url }, ownOpenSecs());
	return [r[@"ok"] boolValue] ? @{ @"ok": @YES, @"bundle": bid } : r;
}

// x86Sim: `x86sim install`, as `simctl install`: on a Mac, CoreSimulator asks CoreSimulatorBridge (a job inside the
// device) to install, and it calls +[IXAppInstallCoordinator installApplication:consumeSource:options:completion:]
// with MIInstallOptions (developerInstall) and the entitlement com.apple.private.mobileinstall.allowedSPI =
// InstallForLaunchServices/UninstallForLaunchServices. That goes to installcoordinationd, which has installd copy
// the bundle into /var/containers/Bundle/Application; containermanagerd makes the data container and LaunchServices
// registers the app, so the home screen shows its icon. (LSApplicationWorkspace installApplication: answers -4,
// unimplemented, on iOS 26.) Uninstall: +[IXAppInstallCoordinator uninstallAppWithBundleID:...], as the Bridge does.
// The log lines are the Bridge path's (core apps.rs waits for them).
static void ownInstall(NSString* path) {
	dlopen("/System/Library/PrivateFrameworks/InstallCoordination.framework/InstallCoordination", RTLD_NOW);
	dlopen("/System/Library/PrivateFrameworks/MobileInstallation.framework/MobileInstallation", RTLD_NOW);
	NSURL* url = [NSURL fileURLWithPath:path];
	NSString* bid = [[NSBundle bundleWithURL:url] bundleIdentifier];
	id opts = [NSClassFromString(@"MIInstallOptions") new];
	MSG(void, id, SEL, BOOL)(opts, sel_getUid("setDeveloperInstall:"), YES);
	// installTargetType 1 = an app (IXSimpleInstaller refuses anything else: "This SPI can only install apps")
	MSG(void, id, SEL, unsigned long)(opts, sel_getUid("setInstallTargetType:"), 1);
	dispatch_semaphore_t done = dispatch_semaphore_create(0);
	__block NSString* result = @"failed (no answer in 120 s)";
	void (^completion)(id, NSError*) = ^(id rec, NSError* err) {
		(void)rec;
		result = err ? [NSString stringWithFormat:@"failed %@", err] : @"ok";
		dispatch_semaphore_signal(done);
	};
	MSG(void, id, SEL, id, BOOL, id, id)(NSClassFromString(@"IXAppInstallCoordinator"),
		sel_getUid("installApplication:consumeSource:options:completion:"), url, NO, opts, completion);
	dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 120 * NSEC_PER_SEC));
	saveApps();
	fprintf(logf_, "install %s (%s): %s\n", path.UTF8String, bid.UTF8String ?: "?", result.UTF8String); fflush(logf_);
}

#if !TARGET_OS_SIMULATOR
// x86Sim (retail): iDroid's installer installs without installd (the bundle in a container of containermanagerd's,
// then registered with LaunchServices), and InstallCoordination drops an uninstall's request there
// (NSCocoaErrorDomain 4097). The other way round: core has removed the app's containers from the device's disk (core
// apps.rs; they are root's in the device, this job is the mobile user), and LaunchServices forgets the app, as
// SpringBoard then does: the app alone, as installd's uninstall does (unregisterApplication: with its bundle's URL,
// which LaunchServices still has; installd's entitlements com.apple.private.coreservices.can-register-install-results
// and can-perform-rebuild-registration: 0.2 s), else a rebuild of the database (installd enumerates every installed
// item for that: some 30 s on an iPhone 14).
static BOOL forgetApp(NSString* bid, NSError** err) {
	id ws = MSG(id, id, SEL)(NSClassFromString(@"LSApplicationWorkspace"), sel_getUid("defaultWorkspace"));
	id proxy = MSG(id, id, SEL, id)(NSClassFromString(@"LSApplicationProxy"), sel_getUid("applicationProxyForIdentifier:"), bid);
	NSURL* url = MSG(id, id, SEL)(proxy, sel_getUid("bundleURL"));
	if (url && MSG(BOOL, id, SEL, id)(ws, sel_getUid("unregisterApplication:"), url) && !MSG(BOOL, id, SEL, id)(ws, sel_getUid("applicationIsInstalled:"), bid))
		return YES;
	MSG(BOOL, id, SEL, BOOL, BOOL, BOOL)(ws, sel_getUid("_LSPrivateRebuildApplicationDatabasesForSystemApps:internal:user:"), YES, NO, NO);
	if (!MSG(BOOL, id, SEL, id)(ws, sel_getUid("applicationIsInstalled:"), bid)) return YES;
	if (err) *err = [NSError errorWithDomain:NSCocoaErrorDomain code:NSFileWriteUnknownError userInfo:@{ NSLocalizedDescriptionKey: @"LaunchServices still lists the app (is its bundle still there?)" }];
	return NO;
}
#endif

static void ownUninstall(NSString* bid) {
	dlopen("/System/Library/PrivateFrameworks/InstallCoordination.framework/InstallCoordination", RTLD_NOW);
	NSError* err = nil;
#if TARGET_OS_SIMULATOR
	BOOL ok = MSG(BOOL, id, SEL, id, BOOL, BOOL, NSError**)(NSClassFromString(@"IXAppInstallCoordinator"),
		sel_getUid("uninstallAppWithBundleID:requestUserConfirmation:waitForDeletion:error:"), bid, NO, YES, &err);
#else
	BOOL ok = forgetApp(bid, &err);
#endif
	saveApps();
	fprintf(logf_, "uninstall %s: %s %s\n", bid.UTF8String, ok ? "ok" : "failed", err.description.UTF8String ?: "");
	fflush(logf_);
}

// x86Sim: an app FrontBoard can open, asked every 250 ms for up to `wait` s. A retail device's installs are not
// installd's (iDroid's installer: core retail/install.rs), and FrontBoard learns such an app a few seconds after
// LaunchServices does: an open meanwhile failed (FBSOpenApplicationServiceErrorDomain 4), so the install answers once
// this does, as an install a simulator answers can be launched at once.
static NSDictionary* ownCanOpen(NSString* bid, double wait) {
	dlopen("/System/Library/PrivateFrameworks/FrontBoardServices.framework/FrontBoardServices", RTLD_NOW);
	id svc = MSG(id, id, SEL)(NSClassFromString(@"FBSSystemService"), sel_getUid("sharedService"));
	SEL can = sel_getUid("canOpenApplication:reason:");
	if (![bid isKindOfClass:NSString.class] || ![svc respondsToSelector:can]) return @{ @"ok": @NO, @"error": @"no bundle id, or no canOpenApplication:reason:" };
	NSDate* end = [NSDate dateWithTimeIntervalSinceNow:wait];
	long long reason = 0;
	while (!MSG(BOOL, id, SEL, id, long long*)(svc, can, bid, &reason)) {
		if (end.timeIntervalSinceNow <= 0) return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"FrontBoard cannot open %@ (reason %lld)", bid, reason] };
		usleep(250000);
	}
	return @{ @"ok": @YES, @"ms": @((long) ((wait - end.timeIntervalSinceNow) * 1000)) };
}

// simctl terminate. FrontBoard (FBSSystemService) ends the app, as CoreSimulatorBridge asks it; its completion often
// came only after its 5 s wait here (or never: visionOS's SurfBoard looks the caller up as an app, "Failed to find
// bundle record for com.x86sim.openurl"), so every terminate took ~6 s. The answer is given as soon as RunningBoard
// no longer has the process (polled every 20 ms), and RunningBoard terminates it directly
// (com.apple.runningboard.terminateprocess) when FrontBoard has not within 1.5 s.
// Once RunningBoard has dropped the process, FrontBoard may still be ending its scene: an open of the same app in that
// window completed with no process and no error, and nothing started (5 of 7 such quick relaunches, 0 of 36 once
// FrontBoard had answered). So the answer also waits for FrontBoard's completion, up to 1 s more.
// Not running: the Bridge's own answer (NSPOSIXErrorDomain 3, "found nothing to terminate": rbsTerminateApp's).
static NSDictionary* ownTerminate(NSString* bid) {
	if (![bid isKindOfClass:NSString.class] || !bid.length) return @{ @"ok": @NO, @"error": @"no bundle id" };
	if (!bridgeRunning(bid)) return rbsTerminateApp(bid);
	dlopen("/System/Library/PrivateFrameworks/FrontBoardServices.framework/FrontBoardServices", RTLD_NOW);
	id svc = MSG(id, id, SEL)(NSClassFromString(@"FBSSystemService"), sel_getUid("sharedService"));
	__block volatile int answered = 0;
	__block BOOL fbsOk = NO;
	void (^completion)(BOOL) = ^(BOOL ok) {
		fbsOk = ok;
		answered = 1;
	};
	// reason 5 = FBSTerminationReasonUserInitiated? the Bridge passes its own; any reason terminates
	MSG(void, id, SEL, id, long, BOOL, id, id)(svc, sel_getUid("terminateApplication:forReason:andReport:withDescription:completion:"),
		bid, 5, NO, @"Termination requested by simulator host", completion);
	uint64_t t0 = clock_gettime_nsec_np(CLOCK_MONOTONIC);
	BOOL rbsTried = NO;
	for (;;) {
		usleep(20000);
		uint64_t ms = (clock_gettime_nsec_np(CLOCK_MONOTONIC) - t0) / 1000000;
		if (!bridgeRunning(bid)) {
			uint64_t gone = ms;
			while (!answered && !rbsTried && ms < gone + 1000) {
				usleep(20000);
				ms = (clock_gettime_nsec_np(CLOCK_MONOTONIC) - t0) / 1000000;
			}
			fprintf(logf_, "terminate %s: gone after %llu ms (%s), answered %s\n", bid.UTF8String, (unsigned long long)gone,
				rbsTried ? "RunningBoard" : answered ? "FrontBoard answered" : "FrontBoard",
				answered ? [NSString stringWithFormat:@"after %llu ms", (unsigned long long)ms].UTF8String : "not in 1 s");
			fflush(logf_);
			return @{ @"ok": @YES };
		}
		// FrontBoard declined (CoreSimulatorBridge's "not running or termination failed"), or has not ended it in 1.5 s:
		// RunningBoard directly (an app gone in between is not a failure: the next turn sees it gone)
		if (!rbsTried && ((answered && !fbsOk) || ms >= 1500)) {
			rbsTried = YES;
			NSDictionary* r = rbsTerminateApp(bid);
			if (![r[@"ok"] boolValue] && bridgeRunning(bid)) return r;
		}
		if (ms >= 15000) return @{ @"ok": @NO, @"error": @"still running after 15 s" };
	}
}

// simctl launch: FrontBoard's open with the Bridge's debug options. Arguments, environment, standard output paths and
// wait-for-debugger are FBSDebugOptionKey* values in the FBSOpenApplicationOptionKeyDebuggingOptions dictionary
// (__DebugOptions), as CoreSimulatorBridge passes them; at the top level FrontBoard only takes __Arguments.
// suspended: in the background (__ActivateSuspended, the Bridge's activate_suspended); url: launched with it
// (__PayloadURL, the Bridge's payload_url); terminate: terminate_running_process.
static NSDictionary* ownLaunch(NSDictionary* q) {
	NSString* bid = ownField(q, @"bundle", NSString.class);
	if (!bid.length) return @{ @"ok": @NO, @"error": @"no bundle id" };
	if ((q[@"args"] && !ownField(q, @"args", NSArray.class)) || (q[@"env"] && !ownField(q, @"env", NSDictionary.class)) ||
		(q[@"stdout"] && !ownField(q, @"stdout", NSString.class)) || (q[@"stderr"] && !ownField(q, @"stderr", NSString.class)))
		return @{ @"ok": @NO, @"error": @"launch: args is a list, env an object, stdout / stderr paths" };
	NSMutableArray* args = [NSMutableArray array];
	for (id a in ownField(q, @"args", NSArray.class)) [args addObject:[a description]];
	NSMutableDictionary* env = [NSMutableDictionary dictionary];
	NSDictionary* qenv = ownField(q, @"env", NSDictionary.class);
	for (id k in qenv) env[[k description]] = [qenv[k] description];
	if ([q[@"terminate"] boolValue] && bridgeRunning(bid)) ownTerminate(bid);
	NSMutableDictionary* d = [@{ @"__UnlockDevice": @YES, @"__ActivateSuspended": @([q[@"suspended"] boolValue]) } mutableCopy];
	if ([q[@"url"] isKindOfClass:NSString.class]) {
		NSURL* u = [NSURL URLWithString:q[@"url"]];
		if (!u) return @{ @"ok": @NO, @"error": [NSString stringWithFormat:@"not a URL: %@", q[@"url"]] };
		d[@"__PayloadURL"] = u;
	}
	NSMutableDictionary* dbg = [NSMutableDictionary new];
	if (args.count) d[@"__Arguments"] = dbg[@"__Arguments"] = args;
	if (env.count) dbg[@"__Environment"] = env;
	if (q[@"stdout"]) dbg[@"__StandardOutPath"] = devPath(q[@"stdout"]);
	if (q[@"stderr"]) dbg[@"__StandardErrorPath"] = devPath(q[@"stderr"]);
	// with __WaitForDebugger FrontBoard answers only once the app runs (after a debugger resumed it): don't hold this
	// job; the caller finds the waiting process itself (core simctl.rs launch: pidof)
	BOOL waits = [q[@"waitForDebugger"] boolValue];
	if (waits) dbg[@"__WaitForDebugger"] = @YES;
	if (dbg.count) d[@"__DebugOptions"] = dbg;
	// An open that FrontBoard completes without error and without a process started nothing: it arrived while
	// FrontBoard was still ending the app's previous process (a terminate + launch in a row). Asked again after a
	// pause, up to 3 s, it starts the app.
	for (int attempt = 0;; attempt++) {
		NSDictionary* r = ownOpenApp(bid, d, waits ? 5 : ownOpenSecs());
		if (waits && ![r[@"ok"] boolValue] && !r[@"nserror"]) return @{ @"ok": @YES, @"pid": @(-1), @"waiting": @YES };
		if (waits || ![r[@"ok"] boolValue] || [r[@"pid"] intValue] > 0 || attempt >= 12) return r;
		usleep(250000);
		if (bridgeRunning(bid)) return r;
		fprintf(logf_, "launch %s: opened without a process (attempt %d): again\n", bid.UTF8String, attempt + 1);
		fflush(logf_);
	}
}

// listapps / get_app_container: LaunchServices' records (LSApplicationProxy), with the keys the Bridge's answers have
// (core simctl.rs reads Path, DataContainer, GroupContainers, CFBundle*, ApplicationType)
static NSString* urlPath(id u) { return [u isKindOfClass:NSURL.class] ? [[u path] stringByStandardizingPath] : nil; }

static NSDictionary* ownAppInfo(id proxy) {
	NSMutableDictionary* a = [NSMutableDictionary new];
	#define PUT(key, sel) { id v = [proxy respondsToSelector:sel_getUid(sel)] ? MSG(id, id, SEL)(proxy, sel_getUid(sel)) : nil; \
		if ([v isKindOfClass:NSURL.class]) v = urlPath(v); if ([v isKindOfClass:NSString.class]) a[key] = v; }
	PUT(@"CFBundleIdentifier", "bundleIdentifier");
	PUT(@"CFBundleDisplayName", "localizedName");
	PUT(@"CFBundleExecutable", "bundleExecutable");
	PUT(@"CFBundleVersion", "bundleVersion");
	PUT(@"CFBundleShortVersionString", "shortVersionString");
	PUT(@"ApplicationType", "applicationType");
	PUT(@"Path", "bundleURL");
	PUT(@"DataContainer", "dataContainerURL");
	#undef PUT
	if (a[@"Path"]) {
		NSString* name = [NSBundle bundleWithPath:a[@"Path"]].infoDictionary[@"CFBundleName"];
		if ([name isKindOfClass:NSString.class]) a[@"CFBundleName"] = name;
	}
	id groups = [proxy respondsToSelector:sel_getUid("groupContainerURLs")] ? MSG(id, id, SEL)(proxy, sel_getUid("groupContainerURLs")) : nil;
	if ([groups isKindOfClass:NSDictionary.class] && [groups count]) {
		NSMutableDictionary* g = [NSMutableDictionary new];
		for (id k in groups) if (urlPath(groups[k])) g[k] = urlPath(groups[k]);
		a[@"GroupContainers"] = g;
	}
	return a;
}

static NSDictionary* ownListApps(void) {
	id w = MSG(id, id, SEL)(NSClassFromString(@"LSApplicationWorkspace"), sel_getUid("defaultWorkspace"));
	NSMutableDictionary* all = [NSMutableDictionary new];
	for (id p in MSG(id, id, SEL)(w, sel_getUid("allInstalledApplications"))) {
		NSDictionary* a = ownAppInfo(p);
		if (a[@"CFBundleIdentifier"]) all[a[@"CFBundleIdentifier"]] = a;
	}
	return @{ @"ok": @YES, @"apps": all };
}

static NSDictionary* ownContainer(NSString* bid) {
	id p = [bid isKindOfClass:NSString.class] ?
		MSG(id, id, SEL, id)(NSClassFromString(@"LSApplicationProxy"), sel_getUid("applicationProxyForIdentifier:"), bid) : nil;
	NSDictionary* a = p ? ownAppInfo(p) : nil;
	// (as the Bridge's app_info answers it)
	if (!a[@"Path"]) return @{ @"ok": @NO, @"error": @"Application not found (domain=NSPOSIXErrorDomain, code=3)" };
	return @{ @"ok": @YES, @"app": a };
}

// simctl push, as -[SimDevice sendPushNotificationForBundleID:jsonPayload:error:]: a payload with
// aps.content-available first launches the app in the background, then the notification:
// +[UNNotificationRequest requestWithIdentifier:pushPayload:bundleIdentifier:] added through a UNUserNotificationCenter
// for that bundle (entitlement com.apple.private.usernotifications.notification-simulator)
static NSDictionary* ownPush(NSString* bid, NSDictionary* payload) {
	if (![bid isKindOfClass:NSString.class] || !bid.length || ![payload isKindOfClass:NSDictionary.class])
		return @{ @"ok": @NO, @"error": @"push: a bundle id and a payload object" };
	NSDictionary* aps = payload[@"aps"];
	if ([aps isKindOfClass:NSDictionary.class] && [aps[@"content-available"] isKindOfClass:NSNumber.class] && [aps[@"content-available"] boolValue])
		ownLaunch(@{ @"bundle": bid ?: @"", @"suspended": @YES });
	dlopen("/System/Library/Frameworks/UserNotifications.framework/UserNotifications", RTLD_NOW);
	id req = MSG(id, id, SEL, id, id, id)(NSClassFromString(@"UNNotificationRequest"),
		sel_getUid("requestWithIdentifier:pushPayload:bundleIdentifier:"), NSUUID.UUID.UUIDString, payload, bid);
	if (!req) return @{ @"ok": @NO, @"error": @"UNNotificationRequest from the payload failed (no \"aps\"?)" };
	id center = MSG(id, id, SEL, id)([NSClassFromString(@"UNUserNotificationCenter") alloc], sel_getUid("initWithBundleIdentifier:"), bid);
	dispatch_semaphore_t done = dispatch_semaphore_create(0);
	__block NSDictionary* r = @{ @"ok": @NO, @"error": @"no answer in 15 s" };
	void (^completion)(NSError*) = ^(NSError* err) {
		r = err ? ownFail(@"push", err) : @{ @"ok": @YES };
		dispatch_semaphore_signal(done);
	};
	MSG(void, id, SEL, id, id)(center, sel_getUid("addNotificationRequest:withCompletionHandler:"), req, completion);
	dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 15 * NSEC_PER_SEC));
	return r;
}
