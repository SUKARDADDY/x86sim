// launchd_sim starts every job as xpcproxy_sim, which becomes the job's program (posix_spawn with SETEXEC). libarm64jit keeps
// the injected libraries out of xpcproxy_sim (host.cpp) and must hand DYLD_INSERT_LIBRARIES on to that program. This one runs
// a copy of itself by that name, which becomes it again. In a phone (x86sim spawn): the device's libsimshim is injected.
#include <errno.h>
#include <fcntl.h>
#include <libgen.h>
#include <mach-o/dyld.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern char** environ;

// 1: the first library of DYLD_INSERT_LIBRARIES is loaded, 0: it is not, -1: the variable is not set
static int injected(void)
{
	const char* list = getenv("DYLD_INSERT_LIBRARIES");
	if (!list)
		return -1;
	char path[1024];
	snprintf(path, sizeof(path), "%.*s", (int)strcspn(list, ":"), list);
	const char* want = strrchr(path, '/') ? strrchr(path, '/') : path;
	for (uint32_t i = 0; i < _dyld_image_count(); i++)
	{
		const char* name = strrchr(_dyld_get_image_name(i), '/');
		if (name && !strcmp(name, want))
			return 1;
	}
	return 0;
}

static int become(const char* path, const char* a1, const char* a2)
{
	posix_spawnattr_t attr;
	posix_spawnattr_init(&attr);
	posix_spawnattr_setflags(&attr, 0x40 /* POSIX_SPAWN_SETEXEC */);
	char* argv[] = { (char*)path, (char*)a1, (char*)a2, NULL };
	printf("cannot become %s: %s\n", path, strerror(posix_spawn(NULL, path, NULL, &attr, argv, environ)));
	return 1;
}

int main(int argc, char** argv)
{
	setbuf(stdout, NULL);
	char self[1024], copy[1024];
	uint32_t size = sizeof(self);
	_NSGetExecutablePath(self, &size);
	const int have = injected(), proxy = !strcmp(basename(argv[0]), "xpcproxy_sim");
	printf("%s: injected library %s\n", proxy ? "xpcproxy_sim" : argc > 1 ? "its program" : "start", have < 0 ? "not asked for" : have ? "loaded" : "not loaded");
	if (proxy)
		return have != 0 ? 1 : become(argv[1], "program", self);
	if (argc > 1)
	{
		unlink(argv[2]);
		rmdir(dirname(argv[2]));
		return have != 1;
	}
	if (have != 1)
		return 1;
	const char* tmp = getenv("TMPDIR");
	snprintf(copy, sizeof(copy), "%s/proxyinsert.XXXXXX", tmp ? tmp : "/tmp");
	if (!mkdtemp(copy))
		return perror(copy), 1;
	strlcat(copy, "/xpcproxy_sim", sizeof(copy));
	int in = open(self, O_RDONLY), out = open(copy, O_WRONLY | O_CREAT | O_EXCL, 0755);
	static char buf[1 << 16];
	for (ssize_t n; (n = read(in, buf, sizeof(buf))) > 0;)
		if (write(out, buf, (size_t)n) != n)
			return perror(copy), 1;
	close(in), close(out);
	return become(copy, self, NULL);
}
