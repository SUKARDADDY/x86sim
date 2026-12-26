// x86Sim: where libsimshim's own diagnostic lines ("simshim: ...") go. Not to the process's standard error: an app's
// stderr is its console (simctl launch --console, --stdout / --stderr, a test's output), where Apple's simulator shows
// only what the app writes. They are appended to the translator's log of this process instead,
// $X86SIM_A64_LOG/<executable>.<pid>.log, beside libarm64jit's own lines (x86sim logs, the hub's Translator logs).
// Standard error only where there is no such log (X86SIM_A64_LOG unset, or the file cannot be opened).
#pragma once
#include <stddef.h>
__attribute__((visibility("hidden"))) void shim_log(const char* line, size_t n);
__attribute__((visibility("hidden"), format(printf, 1, 2))) void shim_logf(const char* fmt, ...);
// and which process this is: its executable's path if a third-party app or one of its extensions, else NULL
// (simshim_load.c)
__attribute__((visibility("hidden"))) const char* shim_app_exe(void);
