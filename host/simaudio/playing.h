// x86Sim: "this app plays sound", from libsimaudio in the app to libsimshim in runningboardd: a lock (flock) the app
// holds on a file of its bundle identifier beside $X86SIM_AUDIO_SOCKET, so it ends with the process however that ends.
#pragma once
#include <CoreFoundation/CoreFoundation.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>

// the file, or -1; flags: O_CREAT or 0
static inline int playing_open(CFStringRef bundle, int flags)
{
	const char* sock = getenv("X86SIM_AUDIO_SOCKET");
	char id[256], path[1024];
	if (!sock || !bundle || !CFStringGetCString(bundle, id, sizeof id, kCFStringEncodingUTF8) || strchr(id, '/') ||
	    snprintf(path, sizeof path, "%s.playing.%s", sock, id) >= (int) sizeof path)
		return -1;
	return open(path, O_RDONLY | O_CLOEXEC | flags, 0644);
}
