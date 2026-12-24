// Files that processes with the same bytes share: agent c's (RAM 23, 24), word for word. In the join take c's whole file.
#include "a64.h"
#include <cstdlib>
#include <ctime>
#include <dirent.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/personality.h>
#include <sys/stat.h>
#include <unistd.h>

namespace a64 {

namespace {

using Parts = std::vector<std::span<const uint8_t>>;

std::string content_key(const Parts &parts) {
    u64 h[2] = {0x9e3779b97f4a7c15ull, 0xc2b2ae3d27d4eb4full};
    for (const auto &p : parts)
        for (size_t k = 0; k + 8 <= p.size(); k += 8) {
            u64 w;
            memcpy(&w, &p[k], 8);
            h[0] = (h[0] ^ w) * 0x9fb21c651e98df25ull; h[0] ^= h[0] >> 32;
            h[1] = (h[1] + w) * 0xd6e8feb86659fd93ull; h[1] ^= h[1] >> 29;
        }
    char s[40];
    snprintf(s, sizeof s, "-%016llx%016llx", (unsigned long long)h[0], (unsigned long long)h[1]);
    return s;
}

// Files made more than two weeks ago go when a new one comes (another runtime's or translator's; a running process keeps
// its mapping, a later one makes the file again).
void drop_old(const std::string &dir) {
    DIR *d = opendir(dir.c_str());
    if (!d) return;
    while (const dirent *e = readdir(d)) {
        struct stat st;
        const std::string p = dir + "/" + e->d_name;
        if (e->d_name[0] != '.' && lstat(p.c_str(), &st) == 0 && S_ISREG(st.st_mode) && time(nullptr) - st.st_mtime > 14 * 86400) unlink(p.c_str());
    }
    closedir(d);
}

int open_same(const std::string &file, const Parts &parts) {
    const int fd = open(file.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    size_t size = 0;
    for (const auto &p : parts) size += p.size();
    struct stat st;
    void *const m = fstat(fd, &st) == 0 && (size_t)st.st_size == size ? mmap(nullptr, size, PROT_READ, MAP_SHARED, fd, 0) : MAP_FAILED;
    bool same = m != MAP_FAILED;
    if (same) {
        const uint8_t *at = (const uint8_t *)m;
        for (const auto &p : parts) { same = same && !memcmp(at, p.data(), p.size()); at += p.size(); }
        munmap(m, size);
    }
    if (same) return fd;
    close(fd);
    unlink(file.c_str());  // cut short by a crash of the host
    return -1;
}

}  // namespace

int content_file(const std::string &name, const Parts &parts) {
    static const bool off = getenv("X86SIM_A64_PAGESHARE") && atoi(getenv("X86SIM_A64_PAGESHARE")) == 0;
    const char *jc = getenv("X86SIM_A64_JITCACHE_DIR");
    // with ASLR (launchd_sim) the bytes hold addresses of one process alone
    if (off || !jc || jc[0] != '/' || !(personality(0xffffffff) & ADDR_NO_RANDOMIZE)) return -1;
    const std::string dir = std::string(jc) + "/patched", file = dir + "/" + name + content_key(parts);
    if (const int fd = open_same(file, parts); fd >= 0) return fd;
    mkdir(dir.c_str(), 0755);
    drop_old(dir);
    const std::string tmp = unique_tmp_path(file);
    const int fd = open(tmp.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0444);
    if (fd < 0) return -1;
    bool ok = true;
    for (const auto &p : parts) ok = ok && write(fd, p.data(), p.size()) == (ssize_t)p.size();
    ok = close(fd) == 0 && ok && rename(tmp.c_str(), file.c_str()) == 0;
    if (!ok) unlink(tmp.c_str());
    return ok ? open_same(file, parts) : -1;
}

}  // namespace a64
