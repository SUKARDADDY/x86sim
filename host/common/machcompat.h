// x86Sim: the Mach calls the guest services make that the simulator SDKs' headers don't declare for every platform.
// Included after the system headers; build/mac-build-arm64-shims.sh copies it beside each service's sources.
//   mach_msg, mach_msg_destroy   marked unavailable in the tvOS / watchOS SDKs' headers; libsystem_kernel has them on
//                                every platform (Apple's own SimulatorHID calls mach_msg)
//   bootstrap_port, bootstrap_look_up / _check_in   not in the simulator SDKs' headers; libxpc has them
#ifndef X86SIM_MACHCOMPAT_H
#define X86SIM_MACHCOMPAT_H
#include <mach/mach.h>

extern mach_msg_return_t x86sim_mach_msg(mach_msg_header_t*, mach_msg_option_t, mach_msg_size_t, mach_msg_size_t,
	mach_port_name_t, mach_msg_timeout_t, mach_port_name_t) __asm__("_mach_msg");
extern void x86sim_mach_msg_destroy(mach_msg_header_t*) __asm__("_mach_msg_destroy");
#define mach_msg x86sim_mach_msg
#define mach_msg_destroy x86sim_mach_msg_destroy

extern mach_port_t bootstrap_port;
extern kern_return_t bootstrap_look_up(mach_port_t, const char*, mach_port_t*);
extern kern_return_t bootstrap_check_in(mach_port_t, const char*, mach_port_t*);

#endif
