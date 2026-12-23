// x86Sim: the iPhone Duo's hinge, the one input no SimulatorHID has a service for. Shared by host/indigohid/hinge.m
// (X86SimHinge.framework: Apple's SimulatorHID plus these) and host/simhid/simhid.m (x86Sim's own SimulatorHID), so a
// Duo has the same hinge with either. x86sim_hinge_add() adds one virtual service to backboardd's event system,
// CLAVPMonitor's {0xff61, 0x5b}: vendor events whose data is an IOCFSerialize'd {source, type, value}
// ("hinge-slider-control" / "range" / degrees, "orientation-picker-control" / "enum" / name) and a button event with
// the standby state, which locationd's CMDeviceStateRelayManager turns into the device state SpringBoard's pose uses
// and the hinge-angle events CoreMotion reads (as Simulator's hinge controls feed it). No hinge sensor service
// (0xff0c/0x21) of our own beside it: with one, iOS 27.3's inner display stayed black after an unfold on some boots.
// No Mac runs a Duo runtime, so there is no Apple host to compare with; the values are the ones the relay reads
// (docs/protocols/SIMHID.md). host/indigohid sends the reports with darwin notifications (state + post):
// com.x86sim.hinge.report = angle * 100 | phase << 16 | (velocity * 100 as int32) << 24 (the relay takes the angle),
// com.x86sim.hinge.pose = the device orientation 1..6 (the relay's orientation and standby inputs).
// Objective-C, manual reference counting; the includer has Foundation.
#ifndef X86SIM_HINGE_H
#define X86SIM_HINGE_H
#include <notify.h>
#include <math.h>
#include <mach/mach_time.h>

// no IOKit headers (the watchOS SDK has none): what is used of them
typedef uint32_t HgOptionBits;
typedef int HgReturn;
extern CFDataRef IOCFSerialize(CFTypeRef object, CFOptionFlags options);
typedef struct __IOHIDEvent* HgEventRef;
typedef struct __IOHIDService* HgServiceRef;
extern HgEventRef IOHIDEventCreateVendorDefinedEvent(CFAllocatorRef, uint64_t, uint32_t, uint32_t, uint32_t, const uint8_t*, CFIndex, HgOptionBits);
extern void IOHIDEventSetIntegerValue(HgEventRef, uint32_t, CFIndex);
extern void IOHIDEventSetPhase(HgEventRef, uint16_t);
extern void IOHIDEventAppendEvent(HgEventRef, HgEventRef, HgOptionBits);
extern HgServiceRef _IOHIDServiceCreateVirtual(CFAllocatorRef, uint64_t, const void* callbacks, void* target, void* refcon);
extern void _IOHIDEventSystemAddService(void* system, HgServiceRef);
extern void _IOHIDServiceDispatchEvent(HgServiceRef, HgEventRef);
// IOHIDEventCreateButtonEvent(allocator, timestamp, button mask, pressure, options)
extern HgEventRef IOHIDEventCreateButtonEvent(CFAllocatorRef, uint64_t, uint32_t, double, HgOptionBits);
typedef struct { const char* name; uint64_t reg; CFDictionaryRef props; HgServiceRef service; } HgService;
// the versioned callback table (version 2: copyMatchingEvent at the end): a property table, nothing else
typedef struct {
	uint64_t version;
	Boolean (*open)(void*, void*, HgOptionBits);
	void (*close)(void*, void*, HgOptionBits);
	CFTypeRef (*copyProperty)(void*, void*, CFStringRef);
	Boolean (*setProperty)(void*, void*, CFStringRef, CFTypeRef);
	void (*setEventCallback)(void*, void*, void*, void*, void*);
	void (*scheduleWithDispatchQueue)(void*, void*, dispatch_queue_t);
	void (*unscheduleFromDispatchQueue)(void*, void*, dispatch_queue_t);
	HgEventRef (*copyEvent)(void*, void*, uint32_t, HgEventRef, HgOptionBits);
	HgReturn (*setOutputEvent)(void*, void*, HgEventRef);
	HgEventRef (*copyMatchingEvent)(void*, void*, CFDictionaryRef);
} HgCallbacks;
static Boolean hg_open(void* t, void* r, HgOptionBits o) { return true; }
static void hg_close(void* t, void* r, HgOptionBits o) {}
static CFTypeRef hg_copyProperty(void* t, void* r, CFStringRef key) {
	CFTypeRef v = t ? CFDictionaryGetValue(((HgService*)t)->props, key) : NULL;
	return v ? CFRetain(v) : NULL;
}
static Boolean hg_setProperty(void* t, void* r, CFStringRef key, CFTypeRef value) { return false; }
static void hg_setEventCallback(void* t, void* r, void* cb, void* a, void* b) {}
static void hg_schedule(void* t, void* r, dispatch_queue_t q) {}
static void hg_unschedule(void* t, void* r, dispatch_queue_t q) {}
static HgEventRef hg_copyEvent(void* t, void* r, uint32_t type, HgEventRef m, HgOptionBits o) { return NULL; }
static HgReturn hg_setOutputEvent(void* t, void* r, HgEventRef e) { return 0; }
static HgEventRef hg_copyMatchingEvent(void* t, void* r, CFDictionaryRef m) { return NULL; }
static const HgCallbacks hg_callbacks = { 2, hg_open, hg_close, hg_copyProperty, hg_setProperty, hg_setEventCallback,
	hg_schedule, hg_unschedule, hg_copyEvent, hg_setOutputEvent, hg_copyMatchingEvent };

static CFDictionaryRef hg_props(NSString* product, int page, int usage) {
	return (CFDictionaryRef)[@{ @"Product": product, @"PrimaryUsagePage": @(page), @"PrimaryUsage": @(usage),
		@"DeviceUsagePairs": @[ @{ @"DeviceUsagePage": @(page), @"DeviceUsage": @(usage) } ], @"Built-In": @YES } retain];
}
static void hg_add(void* sys, HgService* s) {
	s->service = _IOHIDServiceCreateVirtual(kCFAllocatorDefault, s->reg, &hg_callbacks, s, NULL);
	if (s->service) _IOHIDEventSystemAddService(sys, s->service);
}
static void hg_dispatch(HgService* s, HgEventRef e) {
	if (s->service && e) _IOHIDServiceDispatchEvent(s->service, e);
	if (e) CFRelease(e);
}

static HgService hg_avp = { "avp", 0x7863000000000009ull };

static void hg_avp_send(NSDictionary* d) {
	CFDataRef data = IOCFSerialize((CFTypeRef)d, 0);
	if (!data) return;
	hg_dispatch(&hg_avp, IOHIDEventCreateVendorDefinedEvent(kCFAllocatorDefault, mach_absolute_time(), 0xff61, 0x5b, 0,
		CFDataGetBytePtr(data), CFDataGetLength(data), 0));
	CFRelease(data);
}
static void hg_pose(int orientation) {
	HgEventRef b = IOHIDEventCreateButtonEvent(kCFAllocatorDefault, mach_absolute_time(), 0, 0, 0);
	if (b) { IOHIDEventSetIntegerValue(b, (3 << 16) | 2, 0); hg_dispatch(&hg_avp, b); }
	NSString* n = orientation == 3 ? @"landscape-left" : orientation == 4 ? @"landscape-right" : orientation == 5 ? @"faceup"
		: orientation == 6 ? @"facedown" : @"portrait";
	hg_avp_send(@{ @"source": @"orientation-picker-control", @"type": @"enum", @"value": n });
}

// the service, and the reports from host/indigohid's notifications
static void x86sim_hinge_add(void* system) {
	hg_avp.props = hg_props(@"x86Sim AVP", 0xff61, 0x5b);
	hg_add(system, &hg_avp);
	dispatch_queue_t q = dispatch_queue_create("com.x86sim.hinge", DISPATCH_QUEUE_SERIAL);
	int tok;
	notify_register_dispatch("com.x86sim.hinge.report", &tok, q, ^(int t) {
		uint64_t st = 0;
		notify_get_state(t, &st);
		const double deg = (st & 0xffff) / 100.0;
		hg_avp_send(@{ @"source": @"hinge-slider-control", @"type": @"range", @"value": @((long)lround(deg)) });
	});
	notify_register_dispatch("com.x86sim.hinge.pose", &tok, q, ^(int t) {
		uint64_t st = 0;
		notify_get_state(t, &st);
		hg_pose((int)st);
	});
}

// a device with two integrated displays ($SIMULATOR_CAPABILITIES, as host/simfb publishes them): the Duo
__attribute__((unused)) static int x86sim_hinge_wanted(void) {
	const char* cp = getenv("SIMULATOR_CAPABILITIES");
	NSDictionary* caps = cp ? [NSDictionary dictionaryWithContentsOfFile:@(cp)] : nil;
	id inner = caps[@"capabilities"];
	NSArray* disps = [inner isKindOfClass:[NSDictionary class]] ? inner[@"displays"] : caps[@"displays"];
	int n = 0;
	for (NSDictionary* d in [disps isKindOfClass:[NSArray class]] ? disps : @[])
		if ([d isKindOfClass:[NSDictionary class]] && [d[@"displayType"] isEqual:@"integrated"]) n++;
	return n >= 2;
}
#endif
