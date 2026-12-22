// x86Sim (GitHub issue #231): how an interposer of libsimshim calls the function it replaces.
//
// Called by name, the real function is reached through libsimshim's own symbol pointer (__got / __la_symbol_ptr),
// which dyld binds to the real function (interposing leaves the interposing image's own references alone). An app that
// hooks functions by rewriting the symbol pointers of every loaded image (a common hooking library does exactly that)
// rewrites libsimshim's too: its hook then calls the "original" it read from the app's pointer, which is libsimshim's
// interposer, whose call by name went to the hook again; they called each other until the stack ran out (a "guest stack
// overflow" with every frame in libsimshim). SHIM_REAL(fn) calls through a pointer of libsimshim's own in __DATA instead:
// dyld binds it once at load like the symbol pointers (to the real function), and nothing that rewrites symbol pointer
// sections touches it. volatile: the compiler must load it, not fold it back into a direct call through the stub.
#pragma once
#define SHIM_REAL(fn) (*({ static __typeof__(&fn) volatile shim_real_##fn = &fn; shim_real_##fn; }))

#define DYLD_INTERPOSE(_replacement, _replacee) \
	__attribute__((used)) static struct { const void* replacement; const void* replacee; } _interpose_##_replacee \
	__attribute__((section("__DATA,__interpose"))) = { (const void*) (unsigned long) &_replacement, (const void*) (unsigned long) &_replacee };
