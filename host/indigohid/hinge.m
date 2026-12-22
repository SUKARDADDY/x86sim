// x86Sim: the iPhone Duo's hinge beside Apple's SimulatorHID. Loaded by backboardd instead of Apple's SimulatorHID only
// on a device with two integrated displays (mksimdevice: SIMULATOR_HID_SYSTEM_MANAGER = this bundle,
// X86SIM_APPLE_SIMHID = Apple's): its principal class creates Apple's SimHIDSystem with backboardd's event system
// (every other input stays Apple's) and adds the hinge service of hinge.h beside it (x86Sim's own SimulatorHID adds
// the same one itself).
#import <Foundation/Foundation.h>
#include <dlfcn.h>
#include "hinge.h"

@protocol SimulatorClientHIDSystemManager <NSObject>
- (instancetype)initUsingHIDService:(void*)system error:(NSError**)error;
@end

@interface X86SimHingeHIDSystem : NSObject <SimulatorClientHIDSystemManager>
@end

@implementation X86SimHingeHIDSystem {
	id apple;
}
- (instancetype)initUsingHIDService:(void*)system error:(NSError**)error {
	if (!(self = [super init])) return nil;
	const char* p = getenv("X86SIM_APPLE_SIMHID");
	NSBundle* b = p ? [NSBundle bundleWithPath:@(p)] : nil;
	Class c = [b principalClass];
	apple = c ? [[c alloc] initUsingHIDService:system error:error] : nil;
	if (!apple) NSLog(@"x86Sim hinge: Apple's SimulatorHID did not load from %s", p ? p : "(X86SIM_APPLE_SIMHID unset)");
	x86sim_hinge_add(system);
	NSLog(@"x86Sim hinge: Apple's SimulatorHID %@, hinge relay service added", apple ? @"loaded" : @"MISSING");
	return self;
}
@end
