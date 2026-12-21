// x86Sim's own SimulatorHID.framework: a drop-in for Apple's (CoreSimulator's, from the user's Xcode.xip), used when
// Apple's parts are not set up (core applesim::hid, X86SIM_HID=auto|apple|own|0), so a phone has input without anything
// from Xcode. It works at Apple's boundaries, written from what Apple's does there (docs/protocols/SIMHID.md):
//   - backboardd loads it from SIMULATOR_HID_SYSTEM_MANAGER (SimulatorClient's IndigoHIDSystemSpawnLoopback): the
//     principal class SimHIDSystem, -initUsingHIDService:<backboardd's IOHIDEventSystemRef> error:, kept forever;
//   - it adds Apple's virtual HID services per platform to that event system (identifiers, properties, targets);
//   - it registers a receive port at IndigoHIDRegistrationPort, where host/indigohid (job com.x86sim.indigohid) waits
//     as SimulatorKit does on a Mac, and turns each Indigo message it gets into the IOHIDEvents Apple's makes of it,
//     dispatched through the service of the message's target.
// So the host path is the same with either SimulatorHID: host/indigohid reads simhid.sock and sends Indigo messages
// (indigo.h, byte for byte SimulatorKit's), and does what the Mac does outside SimulatorHID. tests/simhid feeds both
// frameworks the same messages (tests/indigo's goldens, SimulatorKit's own) offline and compares what reaches IOKit.
// On an iPhone Duo it also adds the hinge services (host/indigohid/hinge.h), as X86SimHinge does beside Apple's.
// Built on Linux for each platform: build/mac-build-arm64-shims.sh simhid (the platform is the build's: tvOS and watchOS
// have their own service sets, as Apple's per-platform binaries; iOS and visionOS share one).
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#import <objc/message.h>
#include <TargetConditionals.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <dlfcn.h>
#include <notify.h>
#include <stdatomic.h>
#include <math.h>
#include <pwd.h>
#include <time.h>
#include "hinge.h"   // host/indigohid/hinge.h

#if TARGET_OS_TV
#define P_TV 1
#elif TARGET_OS_WATCH
#define P_WATCH 1
#endif

typedef struct __IOHIDEvent* IOHIDEventRef;
typedef struct __IOHIDService* IOHIDServiceRef;
typedef struct __IOHIDEventSystemClient* IOHIDEventSystemClientRef;
typedef void* IOHIDEventSystemRef_;

// IOKit (IOHIDFamily's event constructors, as Apple's SimulatorHID calls them: the argument registers match)
extern IOHIDEventRef IOHIDEventCreateKeyboardEvent(CFAllocatorRef, uint64_t ts, uint32_t page, uint32_t usage, uint32_t down, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateDigitizerFingerEvent(CFAllocatorRef, uint64_t ts, uint32_t index, uint32_t identity,
	uint32_t mask, double x, double y, double z, double tipPressure, double twist, uint32_t range, uint32_t touch, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateScrollEvent(CFAllocatorRef, uint64_t ts, double x, double y, double z, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateRotationEvent(CFAllocatorRef, uint64_t ts, double x, double y, double z, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateScaleEvent(CFAllocatorRef, uint64_t ts, double x, double y, double z, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateTranslationEvent(CFAllocatorRef, uint64_t ts, double x, double y, double z, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateVelocityEvent(CFAllocatorRef, uint64_t ts, double x, double y, double z, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateRelativePointerEvent(CFAllocatorRef, uint64_t ts, double x, double y, double z,
	uint32_t buttons, uint32_t oldButtons, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateMouseEvent(CFAllocatorRef, uint64_t ts, double x, double y, double z, uint32_t buttons, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateDockSwipeEvent(CFAllocatorRef, uint64_t ts, uint32_t mask, uint32_t motion,
	double progress, double x, double y, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateForceEvent(CFAllocatorRef, uint64_t ts, uint32_t behavior, double progress, uint32_t stage,
	double stagePressure, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateGameControllerEvent(CFAllocatorRef, uint64_t ts, uint32_t type, int32_t up, int32_t down,
	int32_t left, int32_t right, int32_t x, int32_t y, int32_t a, int32_t b, int32_t lx, int32_t ly, int32_t rx, int32_t ry,
	int32_t l1, int32_t l2, int32_t r1, int32_t r2, uint32_t options);
extern IOHIDEventRef IOHIDEventCreateQuaternionOrientationEvent(CFAllocatorRef, uint64_t ts, double w, double x, double y,
	double z, uint32_t options);
extern void IOHIDEventSetFloatValue(IOHIDEventRef, uint32_t field, double value);
extern void IOHIDEventSetEventFlags(IOHIDEventRef, uint32_t flags);
extern uint32_t IOHIDEventGetEventFlags(IOHIDEventRef);
extern uint32_t IOHIDEventGetType(IOHIDEventRef);
extern void IOHIDEventSetScrollMomentum(IOHIDEventRef, uint8_t momentum);
extern void _IOHIDEventSystemRemoveService(IOHIDEventSystemRef_, IOHIDServiceRef);
extern IOHIDEventSystemClientRef IOHIDEventSystemClientCreate(CFAllocatorRef);
extern void IOHIDEventSystemClientDispatchEvent(IOHIDEventSystemClientRef, IOHIDEventRef);
#include "machcompat.h"   // host/common: mach_msg, bootstrap_*

// ---- log: <data>/var/log/x86sim-simhid.log and backboardd's stderr
static FILE* g_logf;
static void slog(const char* fmt, ...) {
	va_list ap; va_start(ap, fmt);
	fprintf(stderr, "simhid: "); vfprintf(stderr, fmt, ap); fprintf(stderr, "\n");
	va_end(ap);
	if (!g_logf) {
		const char* p = getenv("SIMHID_LOG");
		char def[1100];
		const char* data = getenv("SIMULATOR_SHARED_RESOURCES_DIRECTORY");
		if ((!p || !*p) && data && *data) { snprintf(def, sizeof def, "%s/var/log/x86sim-simhid.log", data); p = def; }
		if (p && *p) g_logf = fopen(p, "a");
		if (g_logf) setvbuf(g_logf, NULL, _IOLBF, 0);
	}
	if (g_logf) {
		struct timespec ts;
		clock_gettime(CLOCK_REALTIME, &ts);
		fprintf(g_logf, "%llu simhid: ", (unsigned long long)ts.tv_sec * 1000000000ull + ts.tv_nsec);
		va_start(ap, fmt);
		vfprintf(g_logf, fmt, ap);
		va_end(ap);
		fprintf(g_logf, "\n");
	}
}

// ---- virtual services (Apple's SimHIDVirtualService with a SimHIDVirtualServicePropertyProvider): a property table that
// copyProperty answers from and setProperty writes to; no other callbacks (Apple's provider has none)
typedef struct VService {
	NSString* ident;
	NSMutableDictionary* props;
	pthread_mutex_t mu;
	IOHIDServiceRef service;
	bool connected;
	bool upstream;   // Apple TV remote motion: properties it does not have go to com.apple.iphonesimulator.upstream (none here)
	bool fixed;      // one of the services made at start: the host's remove operations leave it alone
} VService;

// Apple's virtual-service callback table: open, close, copyProperty, setProperty, setEventCallback, schedule,
// unschedule, copyEvent, setOutputEvent (no version field); only the ones its delegate has are set
typedef struct {
	void* open; void* close;
	CFTypeRef (*copyProperty)(void* target, void* refcon, CFStringRef key);
	Boolean (*setProperty)(void* target, void* refcon, CFStringRef key, CFTypeRef value);
	void* setEventCallback; void* schedule; void* unschedule; void* copyEvent; void* setOutputEvent;
} Callbacks;
static CFTypeRef v_copyProperty(void* target, void* refcon, CFStringRef key) {
	VService* s = refcon;
	if (!s || !key) return NULL;
	pthread_mutex_lock(&s->mu);
	id v = [s->props[(NSString*)key] retain];
	pthread_mutex_unlock(&s->mu);
	return (CFTypeRef)v;
}
static Boolean v_setProperty(void* target, void* refcon, CFStringRef key, CFTypeRef value) {
	VService* s = refcon;
	if (!s || !key || !value) return false;
	if (s->upstream) return false;   // Apple's forwards these to SimulatorUpstream; without it: not set
	pthread_mutex_lock(&s->mu);
	s->props[(NSString*)key] = (id)value;
	pthread_mutex_unlock(&s->mu);
	return true;
}
static const Callbacks callbacks = { NULL, NULL, v_copyProperty, v_setProperty, NULL, NULL, NULL, NULL, NULL };

static IOHIDEventSystemRef_ hid_system;
// registry IDs: one counter from Apple's base, in creation order (as Apple's)
static _Atomic uint64_t next_service_id = 0x0acefade00000000ull;

static VService* service_new(NSString* ident, NSDictionary* props, const Callbacks* cb) {
	VService* s = calloc(1, sizeof *s);
	s->ident = [ident copy];
	s->props = [props mutableCopy];
	pthread_mutex_init(&s->mu, NULL);
	s->service = _IOHIDServiceCreateVirtual(kCFAllocatorDefault, atomic_fetch_add(&next_service_id, 1), cb ? cb : &callbacks, NULL, s);
	if (!s->service) slog("Unable to create virtual service for %s", [ident UTF8String]);
	return s;
}
static void service_connect(VService* s) {
	if (!s || !s->service || s->connected) return;
	_IOHIDEventSystemAddService(hid_system, s->service);
	s->connected = true;
	slog("Connecting service: %s", [s->ident UTF8String]);
}
static void service_disconnect(VService* s) {
	if (!s || !s->service || !s->connected) return;
	_IOHIDEventSystemRemoveService(hid_system, s->service);
	s->connected = false;
	slog("Disconnecting service: %s", [s->ident UTF8String]);
}
// a removed service lives on 10 s more, as Apple's (IOKit may still be handing it an event)
static void service_release_later(VService* s) {
	dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC), dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
		if (s->service) CFRelease(s->service);
		[s->ident release]; [s->props release];
		pthread_mutex_destroy(&s->mu);
		free(s);
	});
}

// ---- the manager (Apple's SimHIDVirtualServiceManager): the services by Indigo target, under mgr_mu
static pthread_mutex_t mgr_mu = PTHREAD_MUTEX_INITIALIZER;
static NSMutableDictionary* all_services;   // NSNumber(target) -> NSValue(VService*)
static NSMutableDictionary* dynamic_services;   // NSNumber(id) -> {type, properties}: the host's, kept for a restart
static VService *gamepad_svc __attribute__((unused)), *buttons_svc, *keyboard_svc, *builtin_digitizer;
static bool dtuhidd_active, got_keyboard, got_digitizer, got_buttons;

static VService* service_for(uint32_t target) {
	return (VService*)[all_services[@(target)] pointerValue];
}
static void map_target(uint32_t target, VService* s) {
	if (s) all_services[@(target)] = [NSValue valueWithPointer:s];
	else [all_services removeObjectForKey:@(target)];
}

static NSDictionary* pairs_props(NSArray* pairs, int page, int usage, NSDictionary* extra) {
	NSMutableArray* p = [NSMutableArray array];
	for (NSArray* u in pairs) [p addObject:@{ @"DeviceUsagePage": u[0], @"DeviceUsage": u[1] }];
	NSMutableDictionary* d = [NSMutableDictionary dictionaryWithDictionary:@{ @"DeviceUsagePairs": p,
		@"PrimaryUsagePage": @(page), @"PrimaryUsage": @(usage) }];
	if (extra) [d addEntriesFromDictionary:extra];
	return d;
}
static VService* add_fixed(NSString* name, NSDictionary* props, const uint32_t* targets, int n) {
	VService* s = service_new([@"com.apple.SimulatorHID." stringByAppendingString:name], props, NULL);
	s->fixed = true;
	for (int i = 0; i < n; i++) map_target(targets[i], s);
	service_connect(s);
	return s;
}

// the host's dynamic services ($HOME/var/run/SimHIDDynamicServices.plist, this boot's: SIMULATOR_BOOT_TIME), so a
// restarted backboardd has the touchscreens, mouse and trackpad the host made, as Apple's
static NSString* dynamic_path(void) {
	NSString* home = [NSProcessInfo processInfo].environment[@"HOME"];
	return home ? [home stringByAppendingPathComponent:@"/var/run/SimHIDDynamicServices.plist"] : nil;
}
static void save_dynamic(void) {
	NSString* gen = [NSProcessInfo processInfo].environment[@"SIMULATOR_BOOT_TIME"];
	NSString* p = dynamic_path();
	if (!gen || !p) return;
	NSMutableDictionary* ds = [NSMutableDictionary dictionary];
	for (NSNumber* k in dynamic_services) ds[[k stringValue]] = dynamic_services[k];
	[@{ @"SIMULATOR_BOOT_TIME": gen, @"dynamicServices": ds } writeToFile:p atomically:YES];
}
static void created_dynamic(uint32_t id, unsigned type, NSDictionary* props) {
	dynamic_services[@(id)] = @{ @"type": @(type), @"properties": props ?: @{} };
	save_dynamic();
}
static void removed_dynamic(uint32_t id) {
	[dynamic_services removeObjectForKey:@(id)];
	save_dynamic();
}

// service operations (Indigo type 0x7fff0001), under mgr_mu
static void create_digitizer(uint32_t target, NSString* uid, bool builtin) {
	NSString* ident = [@"com.apple.SimulatorHID.ScreenTouchService." stringByAppendingString:uid];
	VService* old = service_for(target);
	if (old) {
		if ([old->ident isEqualToString:ident]) return;
		slog("touchscreen 0x%x: already %s", target, [old->ident UTF8String]);
	}
	NSMutableDictionary* p = [[pairs_props(@[ @[ @13, @4 ] ], 13, 4, @{ @"Built-In": @(builtin), @"DisplayIntegrated": @YES,
		@"displayUUID": uid }) mutableCopy] autorelease];
	if ([uid isEqualToString:@"PurpleMain"]) [p removeObjectForKey:@"displayUUID"];
	VService* s = service_new(ident, p, NULL);
	map_target(target, s);
#if !P_TV
	if (builtin) {
		builtin_digitizer = s;
		map_target(0x32, s);
	}
#endif
	if (!builtin || !dtuhidd_active) service_connect(s);
	created_dynamic(target, 3, @{ @"displayUID": uid, @"isBuiltIn": @(builtin) });
}
// a service the host made (a touchscreen, the mouse, the trackpad, CarPlay's) goes away with every target it has (the
// built-in touchscreen is also 0x32); one of the fixed services is not the host's to remove. (Apple's removes only the
// target named and keeps 0x32 on a touchscreen it disconnected, whose next touch raises in backboardd.)
static void remove_service_at(uint32_t target) {
	VService* s = service_for(target);
	if (!s) return;
	if (s->fixed) { slog("service 0x%x (%s) is not the host's: not removed", target, [s->ident UTF8String]); return; }
	for (NSNumber* k in [all_services allKeys])
		if ([all_services[k] pointerValue] == s) { map_target([k unsignedIntValue], NULL); removed_dynamic([k unsignedIntValue]); }
	if (s == builtin_digitizer) { builtin_digitizer = NULL; got_digitizer = false; }
	if (s == keyboard_svc) keyboard_svc = NULL;
	if (s == buttons_svc) buttons_svc = NULL;
	if (s == gamepad_svc) gamepad_svc = NULL;
	service_disconnect(s);
	service_release_later(s);
}
static void create_pointer(uint32_t id, bool trackpad) {
	NSString* ident = [NSString stringWithFormat:@"com.apple.SimulatorHID.TrackpadService.%u", id];
	VService* old = service_for(id);
	if (old && [old->ident isEqualToString:ident]) return;
	NSDictionary* p = trackpad
		? pairs_props(@[ @[ @13, @12 ], @[ @0xff00, @1 ], @[ @0xff00, @12 ], @[ @1, @1 ], @[ @1, @2 ], @[ @13, @5 ] ], 13, 12, @{ @"Built-In": @NO })
		: pairs_props(@[ @[ @1, @1 ], @[ @1, @2 ] ], 1, 2, @{ @"Built-In": @NO });
	VService* s = service_new(ident, p, NULL);
	service_connect(s);
	map_target(id, s);
	created_dynamic(id, trackpad ? 2 : 1, @{});
}
// CarPlay (iOS): one catch-all service for a CarPlay display, its displayUUID the second CADisplay's (CarPlay's)
static CFTypeRef carplay_copyProperty(void* target, void* refcon, CFStringRef key) {
	if (key && CFEqual(key, CFSTR("displayUUID"))) {
		Class ca = objc_getClass("CADisplay");
		NSArray* ds = ca ? ((id (*)(id, SEL))objc_msgSend)(ca, sel_registerName("displays")) : nil;
		id u = ds.count >= 2 ? ((id (*)(id, SEL))objc_msgSend)(ds[1], sel_registerName("uniqueId")) : nil;
		return (CFTypeRef)[u retain];
	}
	return v_copyProperty(target, refcon, key);
}
static const Callbacks carplay_callbacks = { NULL, NULL, carplay_copyProperty, v_setProperty, NULL, NULL, NULL, NULL, NULL };
static void create_carplay(uint32_t id, bool digitizer) {
	if (service_for(id)) return;
	NSMutableArray* pairs = [NSMutableArray arrayWithObjects:@[ @12, @1 ], @[ @1, @56 ], nil];
	if (digitizer) [pairs insertObject:@[ @13, @4 ] atIndex:0];
	VService* s = service_new(@"com.apple.SimulatorHID.CarPlayCatchAllService",
		pairs_props(pairs, [pairs[0][0] intValue], [pairs[0][1] intValue], @{ @"Built-In": @NO }), &carplay_callbacks);
	service_connect(s);
	map_target(id, s);
	created_dynamic(id, 4, @{ @"hasDigitizer": @(digitizer) });
}

// every value checked: a damaged file (or one of an older x86Sim) loses its bad entries, never the init
static void load_dynamic(void) {
	NSString* p = dynamic_path();
	NSDictionary* d = p ? [NSDictionary dictionaryWithContentsOfFile:p] : nil;
	NSString* gen = [NSProcessInfo processInfo].environment[@"SIMULATOR_BOOT_TIME"];
	if (![d isKindOfClass:[NSDictionary class]] || !gen || ![d[@"SIMULATOR_BOOT_TIME"] isEqual:gen]) return;
	NSDictionary* ds = d[@"dynamicServices"];
	if (![ds isKindOfClass:[NSDictionary class]]) return;
	for (id k in [ds allKeys]) {
		NSDictionary* e = ds[k];
		if (![k isKindOfClass:[NSString class]] || ![e isKindOfClass:[NSDictionary class]] || ![e[@"type"] isKindOfClass:[NSNumber class]]) {
			slog("dynamic services: a bad entry left out");
			continue;
		}
		const uint32_t id = (uint32_t)[k longLongValue];
		NSDictionary* props = [e[@"properties"] isKindOfClass:[NSDictionary class]] ? e[@"properties"] : @{};
		NSString* uid = [props[@"displayUID"] isKindOfClass:[NSString class]] ? props[@"displayUID"] : nil;
		const bool builtin = [props[@"isBuiltIn"] isKindOfClass:[NSNumber class]] && [props[@"isBuiltIn"] boolValue];
		const bool digitizer = [props[@"hasDigitizer"] isKindOfClass:[NSNumber class]] && [props[@"hasDigitizer"] boolValue];
		const NSUInteger type = [e[@"type"] unsignedIntegerValue];
		VService* there = service_for(id);
		if (there && there->fixed) { slog("dynamic services: 0x%x is a fixed service's: left out", id); continue; }
		switch (type) {
		case 1: create_pointer(id, false); break;
		case 2: create_pointer(id, true); break;
		case 3:
			if (!uid.length || uid.length > 63) { slog("dynamic services: touchscreen 0x%x without a display UID: left out", id); continue; }
			create_digitizer(id, uid, builtin);
			break;
		case 4: create_carplay(id, digitizer); break;
		default: slog("Unexpected dynamic service type: %lu", (unsigned long)type); continue;
		}
		slog("restored the host's service 0x%x (type %lu)", id, (unsigned long)type);
	}
}

// Xcode's in-device dtuhidd (Device Hub's remote) synthesizes its own HID while com.apple.coredevice.dtuhidd.active is
// set: the keyboard, the buttons and the built-in touchscreen are taken away then, unless the host sent them an event
static void update_dtuhidd_services(void) {
	VService* s[3] = { keyboard_svc, buttons_svc, builtin_digitizer };
	bool got[3] = { got_keyboard, got_buttons, got_digitizer };
	for (int i = 0; i < 3; i++) {
		if (!s[i] || got[i]) continue;
		if (dtuhidd_active) service_disconnect(s[i]); else service_connect(s[i]);
	}
}
static void dtuhidd_changed(int token) {
	uint64_t st = 0;
	notify_get_state(token, &st);
	pthread_mutex_lock(&mgr_mu);
	if (dtuhidd_active != (st != 0)) {
		dtuhidd_active = st != 0;
		slog("dtuhidd state changed to %s", dtuhidd_active ? "active" : "inactive");
		update_dtuhidd_services();
	}
	pthread_mutex_unlock(&mgr_mu);
}

// the device's Digital Crown on a Vision Pro (MobileGestalt's DeviceIsMuseCapable, as Apple's)
static bool device_has_dial(void) {
	void* mg = dlopen("/usr/lib/libMobileGestalt.dylib", RTLD_NOW);
	bool (*valid)(CFStringRef) = mg ? dlsym(mg, "MGIsQuestionValid") : NULL;
	bool (*answer)(CFStringRef) = mg ? dlsym(mg, "MGGetBoolAnswer") : NULL;
	return valid && answer && valid(CFSTR("DeviceIsMuseCapable")) && answer(CFSTR("DeviceIsMuseCapable"));
}

static void manager_init(void) {
	all_services = [NSMutableDictionary new];
	dynamic_services = [NSMutableDictionary new];
	NSDictionary* builtin = @{ @"Built-In": @YES };
#if P_TV
	// the Siri Remote: motion, buttons, touch surface, one PhysicalDeviceUniqueID (a new one each start, as Apple's)
	NSString* remote = [[NSUUID UUID] UUIDString];
	slog("Apple TV Remote PhysicalDeviceUniqueID = \"%s\"", [remote UTF8String]);
	NSDictionary* rp = @{ @"VendorID": @76, @"ProductID": @614, @"PhysicalDeviceUniqueID": remote };
	static const uint32_t motion_t[] = { 20, 23, 26, 29 }, rbuttons_t[] = { 21, 24, 27, 30 }, rdig_t[] = { 22, 25, 28, 31 };
	VService* motion = add_fixed(@"AppleTVRemoteMotionLiteService", pairs_props(@[ @[ @0xff00, @0x10 ] ], 0xff00, 0x10, rp), motion_t, 4);
	motion->upstream = true;
	add_fixed(@"AppleTVRemoteButtonsService", pairs_props(@[ @[ @12, @1 ] ], 12, 1, rp), rbuttons_t, 4);
	add_fixed(@"AppleTVRemoteDigitizerService", pairs_props(@[ @[ @13, @5 ], @[ @13, @12 ] ], 13, 5, rp), rdig_t, 4);
#endif
#if !P_WATCH
	static const uint32_t pad_t[] = { 11, 12, 13, 14 };
	slog("Gamepad PhysicalDeviceUniqueID = \"SimulatedGamepad\"");
	gamepad_svc = add_fixed(@"GamePadService", pairs_props(@[ @[ @1, @5 ] ], 1, 5, @{ @"PhysicalDeviceUniqueID": @"SimulatedGamepad",
		@"GameControllerType": @1, @"Product": @"Gamepad" }), pad_t, 4);
#endif
#if !P_TV
	static const uint32_t buttons_t[] = { 51 };
#if P_WATCH
	buttons_svc = add_fixed(@"MainScreenButtonsService", pairs_props(@[ @[ @11, @1 ] ], 11, 1, @{ @"Authenticated": @YES, @"Built-In": @YES }), buttons_t, 1);
	static const uint32_t crown_t[] = { 52 };
	add_fixed(@"MainScreenDigitalCrownService", pairs_props(@[ @[ @0xff0b, @1 ] ], 0xff0b, 1, builtin), crown_t, 1);
#else
	buttons_svc = add_fixed(@"MainScreenButtonsService", pairs_props(@[ @[ @11, @1 ] ], 11, 1, @{ @"Authenticated": @YES,
		@"Built-In": @YES, @"PressCountTrackingEnabled": @YES, @"PressCountUsagePairs": @[ @0xc0040 ] }), buttons_t, 1);
#endif
#endif
	if (device_has_dial()) {
		static const uint32_t dial_t[] = { 200 };
		add_fixed(@"DigitalDialService", pairs_props(@[ @[ @1, @0x37 ] ], 1, 0x37, builtin), dial_t, 1);
	}
	static const uint32_t kb_t[] = { 100 };
	keyboard_svc = add_fixed(@"ExternalKeyboardService", pairs_props(@[ @[ @1, @6 ] ], 1, 6, nil), kb_t, 1);
#if !P_TV && !P_WATCH
	static const uint32_t prox_t[] = { 60 };
	add_fixed(@"ProximitySensorService", pairs_props(@[ @[ @0xff00, @8 ] ], 0xff00, 8, @{ @"Built-In": @YES, @"Placement": @1 }), prox_t, 1);
#endif
	static const uint32_t pose_t[] = { 300 }, sel_t[] = { 301 }, man_t[] = { 302 };
	add_fixed(@"PalomaPoseService", pairs_props(@[ @[ @0xff00, @0x72 ] ], 0xff00, 0x72, builtin), pose_t, 1);
	add_fixed(@"SelectionStreamService", pairs_props(@[ @[ @0xff00, @0x71 ] ], 0xff00, 0x71, builtin), sel_t, 1);
	add_fixed(@"ManipulatorService", pairs_props(@[ @[ @0xff00, @0x6f ] ], 0xff00, 0x6f, builtin), man_t, 1);
	@try { load_dynamic(); }
	@catch (NSException* x) { slog("dynamic services not restored: %s", [[x description] UTF8String]); }
}
// dtuhidd's state: read now and at each change (not under mgr_mu: dtuhidd_changed takes it)
static void watch_dtuhidd(void) {
	int tok;
	if (notify_register_dispatch("com.apple.coredevice.dtuhidd.active", &tok, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0),
			^(int t) { dtuhidd_changed(t); }) == NOTIFY_STATUS_OK)
		dtuhidd_changed(tok);
}

// ---- Indigo payloads into IOHIDEvents (Apple's __IOHIDEventFromIndigoHIDData). A payload (IndigoHIDData, 0xa0 bytes,
// packed): u32 type, u64 timestamp at +4 (ns when bit 0 of +0x91 is set: turned into mach ticks), u32 options at +0xc,
// the event from +0x10, s8 parent index at +0x90.
// Every payload is read from a zeroed copy of IND_PAYLOAD_SIZE bytes (a shorter payload's rest reads 0), and no length
// taken from a message reaches past it.
#define IND_PAYLOAD_SIZE 0xa0u
#define P32(o) (*(const uint32_t*)(p + (o)))
#define PF64(o) ({ double v_; memcpy(&v_, p + (o), 8); v_; })
#define PF32(o) ({ float v_; memcpy(&v_, p + (o), 4); (double)v_; })
static double ns_to_ticks;
static uint32_t keyboard_type;

static void update_keyboard_type(uint32_t type) {
	// a host keyboard type 0xcc..0xce (GraphicsServices' ANSI / ISO / JIS) sets the hardware keyboard attached with it
	if (keyboard_type == type || type - 0xcc > 2) return;
	keyboard_type = type;
	static void (*gs)(Boolean, uint8_t, uint32_t);
	if (!gs) gs = dlsym(RTLD_DEFAULT, "GSEventSetHardwareKeyboardAttachedWithCountryCodeAndType");
	if (!gs) {
		void* h = dlopen("/System/Library/PrivateFrameworks/GraphicsServices.framework/GraphicsServices", RTLD_NOW);
		gs = h ? dlsym(h, "GSEventSetHardwareKeyboardAttachedWithCountryCodeAndType") : NULL;
	}
	if (gs) gs(1, 0, type - 0xcc);
}

static int32_t fixed16(double v) {
	if (isnan(v)) return INT32_MIN;
	double f = v * 65536.0;
	return f >= 2147483647.0 ? INT32_MAX : f <= -2147483648.0 ? INT32_MIN : (int32_t)f;
}

static IOHIDEventRef paloma_collection(const uint8_t* p, uint64_t ts) {
	// visionOS look and pinch (VisionDeviceKitExtension's IndigoHIDMessageForPalomaCollection): a collection with a child
	// per hand (u32 data length at +0x14 / +0x1b, data at +0x18 / +0x1f, u16 phase at +0x23 / +0x25, position floats at
	// +0x47 / +0x67, quaternion x y z w at +0x57 / +0x77) unless +0x22 says no hands, and the gaze (origin at +0x27,
	// direction at +0x37)
	const uint32_t opt = P32(0xc);
	IOHIDEventRef top = IOHIDEventCreateVendorDefinedEvent(kCFAllocatorDefault, ts, 0xff00, 0x6f, 0xd, NULL, 0, 2);
	IOHIDEventSetPhase(top, 2);
	if (!p[0x22]) {
		const struct { unsigned len, data, phase, pos, quat; uint32_t options; } h[2] = {
			{ 0x14, 0x18, 0x23, 0x47, 0x57, 2 }, { 0x1b, 0x1f, 0x25, 0x67, 0x77, opt } };
		IOHIDEventRef hand[2];
		for (int i = 0; i < 2; i++) {
			// the hand's data, at most what the payload has after it (real messages carry 3 bytes)
			uint32_t len = P32(h[i].len);
			if (len > IND_PAYLOAD_SIZE - h[i].data) len = IND_PAYLOAD_SIZE - h[i].data;
			hand[i] = IOHIDEventCreateVendorDefinedEvent(kCFAllocatorDefault, ts, 0xff00, 0x70, 0xd, p + h[i].data, len, h[i].options);
			uint16_t ph; memcpy(&ph, p + h[i].phase, 2);
			IOHIDEventSetPhase(hand[i], ph);
			IOHIDEventRef t = IOHIDEventCreateTranslationEvent(kCFAllocatorDefault, ts, PF32(h[i].pos), PF32(h[i].pos + 4), PF32(h[i].pos + 8), opt);
			IOHIDEventRef q = IOHIDEventCreateQuaternionOrientationEvent(kCFAllocatorDefault, ts, PF32(h[i].quat + 12), PF32(h[i].quat),
				PF32(h[i].quat + 4), PF32(h[i].quat + 8), opt);
			IOHIDEventAppendEvent(hand[i], t, 0); IOHIDEventAppendEvent(hand[i], q, 0);
			CFRelease(t); CFRelease(q);
		}
		IOHIDEventAppendEvent(top, hand[0], 0); IOHIDEventAppendEvent(top, hand[1], 0);
		CFRelease(hand[0]); CFRelease(hand[1]);
	}
	IOHIDEventRef gaze = IOHIDEventCreateVendorDefinedEvent(kCFAllocatorDefault, ts, 0xff00, 0x71, 0xd, NULL, 0, 2);
	IOHIDEventRef o = IOHIDEventCreateTranslationEvent(kCFAllocatorDefault, ts, PF32(0x27), PF32(0x2b), PF32(0x2f), 1);
	IOHIDEventRef d = IOHIDEventCreateRotationEvent(kCFAllocatorDefault, ts, PF32(0x37), PF32(0x3b), PF32(0x3f), 1);
	IOHIDEventAppendEvent(gaze, o, 0); IOHIDEventAppendEvent(gaze, d, 0);
	CFRelease(o); CFRelease(d);
	IOHIDEventAppendEvent(top, gaze, 0);
	CFRelease(gaze);
	return top;
}

static IOHIDEventRef paloma_pose(const uint8_t* p, uint64_t ts) {
	// the device's pose: position floats at +0x34, quaternion x y z w at +0x44
	IOHIDEventRef e = IOHIDEventCreateVendorDefinedEvent(kCFAllocatorDefault, ts, 0xff00, 0x72, 0xd, NULL, 0, P32(0xc));
	IOHIDEventRef t = IOHIDEventCreateTranslationEvent(kCFAllocatorDefault, ts, PF32(0x34), PF32(0x38), PF32(0x3c), 0);
	IOHIDEventRef q = IOHIDEventCreateQuaternionOrientationEvent(kCFAllocatorDefault, ts, PF32(0x50), PF32(0x44), PF32(0x48), PF32(0x4c), 0);
	IOHIDEventAppendEvent(e, t, 0); IOHIDEventAppendEvent(e, q, 0);
	CFRelease(t); CFRelease(q);
	return e;
}

#if P_WATCH
static void watch_gesture(uint32_t type) {
	// Apple's watchOS SimulatorHID hands it to WatchGestures' -[WAGSimulatorServerInterface handleGestureType:]
	static id wag;
	static dispatch_once_t once;
	dispatch_once(&once, ^{
		dlopen("/System/Library/PrivateFrameworks/WatchGestures.framework/WatchGestures", RTLD_NOW);
		Class c = objc_getClass("WAGSimulatorServerInterface");
		wag = c ? [[c alloc] init] : nil;
	});
	if (!wag) { slog("Failed to allocate WAGSimulatorServerInterface"); return; }
	((void (*)(id, SEL, long))objc_msgSend)(wag, sel_registerName("handleGestureType:"), type);
}
#endif

// type 1 (and a type 2 with a code nobody has): the value at +0x10 picks it
static IOHIDEventRef type1_event(const uint8_t* p, uint64_t ts, uint32_t v) {
	if (v == 301 || v == 302) return paloma_collection(p, ts);
	if (v == 300) return paloma_pose(p, ts);
#if P_WATCH
	if (v == 0x46) { watch_gesture(P32(0x14)); return NULL; }
#endif
	uint32_t len = v > IND_PAYLOAD_SIZE - 0x14 ? IND_PAYLOAD_SIZE - 0x14 : v;   // Apple's takes <v> bytes from +0x14, past the payload
	return IOHIDEventCreateVendorDefinedEvent(kCFAllocatorDefault, ts, 0xff00, 0x10, 0xd, p + 0x14, len, P32(0xc));
}

// the Indigo button codes (SimulatorKit's IndigoHIDButtonKeyCode) and what Apple's makes of them: page << 16 | usage
static uint32_t button_usage(uint32_t code) {
	switch (code) {
	case 0: return 0xc0040;        // home / menu
	case 1: return 0xc0030;        // lock / power
	case 0x190: return 0xc0080;    // select
	case 0x191: return 0x10086;    // the Siri Remote's menu (back)
	case 0x192: return 0xc0060;    // TV
	case 0x193: return 0xc0004;    // the Siri Remote's microphone
	case 0x194: return 0xc00cd;    // play / pause
	case 0x195: return 0xc00e9;    // volume up
	case 0x196: return 0xc00ea;    // volume down
	case 0x197: return 0xc0204;
	case 500: return 0xc01ba;      // wallet
	case 0x3f0: return 0xc00b8;
	case 0x3f2: return 0xc00cf;    // Siri
	case 2000: return 0xc0223;
	case 2001: return 0xc0224;
	case 3000: return 0xc0095;     // the Watch's side button
	case 3001: return 0xff010200;  // the Watch Ultra's action button
	case 3002: return 0xb002d;     // the iPhone's action button
	}
	return 0;
}

static IOHIDEventRef event_from(uint8_t* p) {
	if (p[0x91] & 1) {   // the host's ns into mach ticks
		uint64_t ns; memcpy(&ns, p + 4, 8);
		uint64_t t = (uint64_t)((double)ns * ns_to_ticks);
		memcpy(p + 4, &t, 8);
	}
	uint64_t ts; memcpy(&ts, p + 4, 8);
	const uint32_t type = P32(0), opt = P32(0xc);
	CFAllocatorRef a = kCFAllocatorDefault;
	switch (type) {
	case 1: return type1_event(p, ts, P32(0x10));
	case 2: {
		const uint32_t code = P32(0x10), down = P32(0x14) & 1;
		if (code == 0x2710) {   // a key (SimulatorKit's ForKeyboardArbitrary)
			update_keyboard_type(P32(0x20));
			return IOHIDEventCreateKeyboardEvent(a, ts, 7, P32(0x1c), down, opt);
		}
		if (code == 0x2711) return IOHIDEventCreateKeyboardEvent(a, ts, P32(0x24), P32(0x1c), down, opt);   // ForHIDArbitrary
		if (code == 2002) return IOHIDEventCreateMouseEvent(a, ts, 0, 0, 0, down, opt);
		const uint32_t u = button_usage(code);
		if (u) return IOHIDEventCreateKeyboardEvent(a, ts, u >> 16, u & 0xffff, down, opt);
		return type1_event(p, ts, code);
	}
	case 4: return IOHIDEventCreateTranslationEvent(a, ts, PF64(0x10), PF64(0x18), PF64(0x20), opt);
	case 5: return IOHIDEventCreateRotationEvent(a, ts, PF64(0x10), PF64(0x18), PF64(0x20), opt);
	case 6: {
		const uint32_t how = P32(0x10);
		if (how & 8) return IOHIDEventCreateScrollEvent(a, ts, PF64(0x14), PF64(0x1c), PF64(0x24), opt);
		if (how & 0x10) return IOHIDEventCreateMouseEvent(a, ts, PF64(0x14), PF64(0x1c), PF64(0x24), 0, opt);
		IOHIDEventRef e = IOHIDEventCreateScrollEvent(a, ts, PF64(0x14), PF64(0x1c), PF64(0x24), opt);
		uint16_t ph; memcpy(&ph, p + 0x34, 2);
		IOHIDEventSetPhase(e, ph);
		IOHIDEventSetScrollMomentum(e, p[0x38]);
		return e;
	}
	case 7: return IOHIDEventCreateScaleEvent(a, ts, PF64(0x10), PF64(0x18), PF64(0x20), opt);
	case 9: return IOHIDEventCreateVelocityEvent(a, ts, PF64(0x14), PF64(0x1c), PF64(0x24), opt);
	case 0xb: {   // a digitizer contact: index, identity, mask, x y z, pressure, twist, range, touch; then its fields
		IOHIDEventRef e = IOHIDEventCreateDigitizerFingerEvent(a, ts, P32(0x10), P32(0x14), P32(0x18), PF64(0x1c), PF64(0x24),
			PF64(0x2c), PF64(0x34), PF64(0x3c), P32(0x44), P32(0x48), opt);
		const uint32_t F = 0xb << 16;
		IOHIDEventSetIntegerValue(e, F | 4, P32(0x54));           // transducer type
		IOHIDEventSetIntegerValue(e, F | 25, P32(0x50));          // display integrated
		if (!P32(0x50)) {
			IOHIDEventSetEventFlags(e, opt);
			IOHIDEventSetIntegerValue(e, F | 8, P32(0x44));       // range
			IOHIDEventSetIntegerValue(e, F | 9, P32(0x48));       // touch
		}
		if (P32(0x54) == 3) IOHIDEventSetIntegerValue(e, F | 22, 1);   // a hand: collection
		if (PF64(0x70) != 0) {
			IOHIDEventSetFloatValue(e, F | 20, PF64(0x70));      // major radius
			IOHIDEventSetFloatValue(e, F | 21, PF64(0x78));      // minor radius
			IOHIDEventSetFloatValue(e, F | 17, PF64(0x58));      // quality
			IOHIDEventSetFloatValue(e, F | 18, PF64(0x60));      // density
			IOHIDEventSetFloatValue(e, F | 19, PF64(0x68));      // irregularity
		}
		IOHIDEventSetIntegerValue(e, F | 27, P32(0x80));
		return e;
	}
	case 0x11: return IOHIDEventCreateRelativePointerEvent(a, ts, PF64(0x10), PF64(0x18), PF64(0x20), P32(0x28), P32(0x28), opt);
	case 0x17: {
		uint16_t motion; memcpy(&motion, p + 0x14, 2);
		return IOHIDEventCreateDockSwipeEvent(a, ts, P32(0x10), motion, PF64(0x18), PF64(0x20), PF64(0x28), opt);
	}
	case 0x20: return IOHIDEventCreateForceEvent(a, ts, P32(0x10), PF64(0x14), P32(0x1c), PF64(0x20), opt);
	case 0x23:   // the game controller: 16 doubles up down left right A B X Y L1 R1 L2 R2 LX LY RX RY, as 16.16
		return IOHIDEventCreateGameControllerEvent(a, ts, 1, fixed16(PF64(0x10)), fixed16(PF64(0x18)), fixed16(PF64(0x20)),
			fixed16(PF64(0x28)), fixed16(PF64(0x40)), fixed16(PF64(0x48)), fixed16(PF64(0x30)), fixed16(PF64(0x38)),
			fixed16(PF64(0x70)), fixed16(PF64(0x78)), fixed16(PF64(0x80)), fixed16(PF64(0x88)), fixed16(PF64(0x50)),
			fixed16(PF64(0x60)), fixed16(PF64(0x58)), fixed16(PF64(0x68)), opt);
	case 0x7a41: {   // a pointer's button: mask, number, state
		IOHIDEventRef e = IOHIDEventCreateButtonEvent(a, ts, P32(0x10), 0, 0);
		IOHIDEventSetIntegerValue(e, 0x20001, P32(0x14));
		IOHIDEventSetIntegerValue(e, 0x20004, P32(0x18));
		return e;
	}
	}
	return NULL;
}

// the target a payload names (Apple's IndigoHIDDataTarget)
static uint32_t payload_target(const uint8_t* p) {
	switch (P32(0)) {
	case 1: return P32(0x10);
	case 2: return P32(0x18);
	case 0xb: return P32(0x4c);
	case 0x7a41: return P32(0x1c);
	default: return P32(0x2c);   // 6, 0x11
	}
}

static IOHIDEventSystemClientRef client;

// which service takes the event of a message whose first payload is p (Apple's serviceForIndigoHIDData:), under mgr_mu.
// NULL and *drop: nowhere (Apple's raises "unexpected target" there, which ends backboardd; here it is logged)
static VService* service_for_payload(const uint8_t* p, bool* drop) {
	const uint32_t type = P32(0);
	*drop = false;
#if P_TV
	if (type == 1) return service_for(20);   // the remote's motion
	const bool by_target = type == 2 || type == 6 || type == 0xb || type == 0x11;
#else
	const bool by_target = type == 1 || type == 2 || type == 6 || type == 0xb || type == 0x11;
#endif
	if (by_target) {
		const uint32_t t = payload_target(p);
		VService* s = service_for(t);
		if (!s && t != 1) {
			NSMutableArray* known = [NSMutableArray array];
			for (NSNumber* k in all_services) [known addObject:[k stringValue]];
			slog("Encountered HID event with unexpected target %u not in known targets: %s (dropped)", t,
				[[known componentsJoinedByString:@" "] UTF8String]);
			*drop = true;
		}
		return s;
	}
#if !P_WATCH
	if (type == 0x23) return gamepad_svc;
#endif
	slog("Encountered HID event with unexpected type: %u", type);
	return NULL;
}

// an event from the host for a service dtuhidd took away brings it back (Apple's ensureServiceActiveForIndigoHIDData:)
static void ensure_active(const uint8_t* p, VService* s) {
	const uint32_t type = P32(0);
	if (!(type == 2 || type == 6 || type == 0xb || type == 0x11) || !s) return;
	bool reconnect = false;
	if (s == keyboard_svc) { got_keyboard = true; reconnect = !s->connected; }
	if (s == buttons_svc) { got_buttons = true; reconnect = !s->connected; }
	if (s == builtin_digitizer) { got_digitizer = true; reconnect = !s->connected; }
	if (reconnect) {
		slog("Connecting dtuhidd-suppressed service due to IndigoHID event: %s", [s->ident UTF8String]);
		service_connect(s);
	}
}

static void handle_message(const uint8_t* m, size_t size) {
	if (size < 0x20) return;
	const uint32_t psize = *(const uint32_t*)(m + 0x18);
	const unsigned count = m[0x1c];
	if (psize < 0x10 || 0x20 + (size_t)psize * count > size || !count) { slog("short message (%zu bytes)", size); return; }
	// each payload copied into IND_PAYLOAD_SIZE zeroed bytes: what a short payload does not have reads 0
	uint8_t (*pl)[IND_PAYLOAD_SIZE] = calloc(count, IND_PAYLOAD_SIZE);
	if (!pl) return;
	for (unsigned i = 0; i < count; i++) memcpy(pl[i], m + 0x20 + (size_t)i * psize, psize < IND_PAYLOAD_SIZE ? psize : IND_PAYLOAD_SIZE);
	uint8_t* p0 = pl[0];
	if (*(uint32_t*)p0 == 0x7fff0001) {   // a service operation
		const uint32_t op = *(uint32_t*)(p0 + 0x10), target = *(uint32_t*)(p0 + 0x20);
		pthread_mutex_lock(&mgr_mu);
		switch (op) {
		case 1: {
			if (!(target & 0x40000000)) slog("Invalid target_id, expected the ScreenID mask bit (0x%x)", target);
			char uid[65] = { 0 };
			memcpy(uid, p0 + 0x25, 64);
			if (strnlen((char*)p0 + 0x25, 64) >= 64) slog("display UID too long");
			NSString* u = [NSString stringWithUTF8String:uid];
			if (u.length) create_digitizer(target, u, p0[0x24] != 0); else slog("touchscreen 0x%x without a display UID", target);
			break;
		}
		case 2:
			if (!(target & 0x40000000)) slog("Invalid target_id, expected the ScreenID mask bit (0x%x)", target);
			remove_service_at(target);
			break;
		case 3: slog("Creating trackpad service with ID %u", target); create_pointer(target, true); break;
		case 4: slog("Removing trackpad service with ID %u", target); remove_service_at(target); break;
		case 5: slog("Creating mouse service with ID %u", target); create_pointer(target, false); break;
		case 6: slog("Removing mouse service with ID %u", target); remove_service_at(target); break;
#if !P_TV && !P_WATCH
		case 7: create_carplay(target, p0[0x24] != 0); break;
		case 8: remove_service_at(target); break;
#endif
		}
		pthread_mutex_unlock(&mgr_mu);
		free(pl);
		return;
	}
	// the event: the first payload's, its children the others' (each appended to the payload its +0x90 names, -1 the
	// top); a trackpad's touch frames go as children of a pointer event made of its pointer payload
	IOHIDEventRef top;
	unsigned first;
	IOHIDEventRef slot[256] = { NULL };
	if (*(uint32_t*)p0 == 0xb && *(uint32_t*)(p0 + 0x4c) == 0x35) {
		const uint8_t* ptr = NULL;
		for (unsigned i = 0; i < count; i++) if (*(uint32_t*)pl[i] == 0x11) ptr = pl[i];
		double dx = 0, dy = 0, dz = 0; uint32_t b = 0;
		if (ptr) { memcpy(&dx, ptr + 0x10, 8); memcpy(&dy, ptr + 0x18, 8); memcpy(&dz, ptr + 0x20, 8); b = *(uint32_t*)(ptr + 0x28); }
		top = IOHIDEventCreateRelativePointerEvent(kCFAllocatorDefault, mach_absolute_time(), dx, dy, dz, b, b, 0);
		first = 0;
	} else {
		top = event_from(p0);
		first = 1;
	}
	if (!top) { free(pl); return; }
	slot[0] = top;
	for (unsigned i = first; i < count; i++) {
		uint8_t* p = pl[i];
		IOHIDEventRef e = event_from(p);
		if (!e) { slot[i] = NULL; continue; }
		if (IOHIDEventGetType(e) == 6 && (IOHIDEventGetEventFlags(e) & 0x10000)) { slot[i] = NULL; CFRelease(e); continue; }
		// the parent: an earlier payload's event (one that is in the tree), else the top. Apple's takes any index:
		// its own payload's (an event appended to itself never returns) or a later one's (nothing there yet)
		IOHIDEventRef parent = top;
		if (psize >= 0x91 && (int8_t)p[0x90] != -1) {
			const unsigned j = (uint8_t)p[0x90];
			if (j < i && slot[j]) parent = slot[j];
			else slog("payload %u names payload %u as its parent: under the top", i, j);
		}
		if (parent == e) parent = NULL;
		if (parent) { IOHIDEventAppendEvent(parent, e, 0); slot[i] = e; }   // kept alive by its parent
		else slot[i] = NULL;
		CFRelease(e);
	}
	free(pl);
	pthread_mutex_lock(&mgr_mu);
	bool drop;
	uint8_t head[IND_PAYLOAD_SIZE];
	memset(head, 0, sizeof head);
	memcpy(head, m + 0x20, psize < IND_PAYLOAD_SIZE ? psize : IND_PAYLOAD_SIZE);
	VService* s = service_for_payload(head, &drop);
	if (s) {
		ensure_active(head, s);
		if (s->connected) _IOHIDServiceDispatchEvent(s->service, top);
		else slog("event for the disconnected %s dropped", [s->ident UTF8String]);
	} else if (!drop && client) IOHIDEventSystemClientDispatchEvent(client, top);
	pthread_mutex_unlock(&mgr_mu);
	CFRelease(top);
}

// ---- the port host/indigohid sends to: registered at IndigoHIDRegistrationPort, read by its own thread (one message
// at a time, in order, as Apple's serial queue)
static mach_port_t hid_port;
static void* receive_thread(void* arg) {
	size_t cap = 0x1000;
	uint8_t* buf = malloc(cap + 0x100);
	for (;;) {
		mach_msg_header_t* h = (mach_msg_header_t*)buf;
		memset(h, 0, sizeof *h);
		kern_return_t kr = mach_msg(h, MACH_RCV_MSG | MACH_RCV_LARGE, 0, (mach_msg_size_t)cap, hid_port, 0, MACH_PORT_NULL);
		if (kr == MACH_RCV_TOO_LARGE) {
			cap = h->msgh_size + 0x100;
			buf = realloc(buf, cap + 0x100);
			continue;
		}
		if (kr) { slog("Failed to retrieve HID event.  Result = 0x%08x.", kr); usleep(100000); continue; }
		// an Indigo message carries no ports or memory: one that does is not the host's
		if (h->msgh_bits & MACH_MSGH_BITS_COMPLEX) { slog("a complex message (id %d) dropped", h->msgh_id); mach_msg_destroy(h); continue; }
		@autoreleasepool { handle_message(buf, h->msgh_size); }
		mach_msg_destroy(h);
	}
	return NULL;
}

static bool register_port(void) {
	mach_port_t reg;
	kern_return_t kr = bootstrap_look_up(bootstrap_port, "IndigoHIDRegistrationPort", &reg);
	if (kr) { slog("IndigoHIDRegistrationPort: 0x%x (is host/indigohid's job there?)", kr); return false; }
	if (mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &hid_port)) { mach_port_deallocate(mach_task_self(), reg); return false; }
	mach_msg_header_t h = { 0 };
	h.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND);
	h.msgh_size = sizeof h;
	h.msgh_remote_port = reg;
	h.msgh_local_port = hid_port;
	kr = mach_msg(&h, MACH_SEND_MSG, sizeof h, 0, MACH_PORT_NULL, 0, MACH_PORT_NULL);
	mach_port_deallocate(mach_task_self(), reg);
	if (kr) { slog("registering at IndigoHIDRegistrationPort: 0x%x", kr); mach_port_mod_refs(mach_task_self(), hid_port, MACH_PORT_RIGHT_RECEIVE, -1); return false; }
	return true;
}

@protocol SimulatorClientHIDSystemManager <NSObject>
- (instancetype)initUsingHIDService:(IOHIDEventSystemRef_)system error:(NSError**)error;
@end

@interface SimHIDSystem : NSObject <SimulatorClientHIDSystemManager>
@end

@implementation SimHIDSystem
- (instancetype)initUsingHIDService:(IOHIDEventSystemRef_)system error:(NSError**)error {
	if (!(self = [super init])) return nil;
	static bool once;
	if (!system || once) { if (error) *error = [NSError errorWithDomain:NSPOSIXErrorDomain code:EINVAL userInfo:nil]; [self release]; return nil; }
	once = true;
	mach_timebase_info_data_t tb;
	mach_timebase_info(&tb);
	ns_to_ticks = 1.0 / ((double)tb.numer / (double)tb.denom);
	hid_system = system;
	CFRetain(system);
	pthread_mutex_lock(&mgr_mu);
	manager_init();
	pthread_mutex_unlock(&mgr_mu);
	watch_dtuhidd();
	if (x86sim_hinge_wanted()) { x86sim_hinge_add(system); slog("hinge and relay services added (two integrated displays)"); }
	if (!register_port()) {
		if (error) *error = [NSError errorWithDomain:NSPOSIXErrorDomain code:ESRCH userInfo:nil];
		[self release];
		return nil;
	}
	client = IOHIDEventSystemClientCreate(kCFAllocatorDefault);
	pthread_t t;
	pthread_create(&t, NULL, receive_thread, NULL);
	pthread_detach(t);
	slog("SimHIDSystem ready: registered at IndigoHIDRegistrationPort");
	return self;
}
@end
