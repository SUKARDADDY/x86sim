// The A64JC06 .live profile. Keep the previous sessions in file order so a
// save merges sorted runs instead of allocating a hash node for every block
// and sorting the entire history again. The on-disk record is still 24 bytes.
#pragma once
#include <algorithm>
#include <array>
#include <cstdint>
#include <cstdio>
#include <vector>

namespace a64::live {
struct Entry {
    std::uint64_t desc;
    std::uint32_t flags, age;
};
struct Record {
    Entry entry;
    std::uint64_t reserved;
};
static_assert(sizeof(Entry) == 16 && sizeof(Record) == 24);
using Profile = std::vector<Entry>;
using Descriptors = std::vector<std::uint64_t>;

// age: the first read of a session: every entry is one session older (merge resets the blocks it uses)
inline Profile read(FILE *f, std::uint64_t count, bool v2, std::uint32_t keep, bool age = true) {
    Profile entries;
    entries.reserve(std::min<std::uint64_t>(count, 1u << 22));
    std::array<Record, 256> buf;
    while (count) {
        const size_t want = std::min<std::uint64_t>(count, buf.size());
        const size_t got = std::fread(buf.data(), sizeof(Record), want, f);
        for (size_t i = 0; i < got; ++i) {
            auto e = buf[i].entry;
            if (!v2) e = {e.desc, 1, 0};
            if (age) {
                if (e.age >= keep) continue;
                ++e.age;
            }
            entries.push_back(e);
        }
        if (got != want) break;
        count -= got;
    }
    // Older writers need not have sorted their descriptors. For duplicate
    // records, preserve the old last-entry-wins rule.
    const auto less = [](Entry a, Entry b) { return a.desc < b.desc; };
    if (!std::is_sorted(entries.begin(), entries.end(), less))
        std::stable_sort(entries.begin(), entries.end(), less);
    return entries;
}

inline void merge(Profile &history, Descriptors translated, Descriptors used) {
    if (!std::is_sorted(translated.begin(), translated.end())) std::sort(translated.begin(), translated.end());
    if (!std::is_sorted(used.begin(), used.end())) std::sort(used.begin(), used.end());
    Profile next;
    next.reserve(history.size() + translated.size() + used.size());
    auto old = history.begin();
    auto dyn = translated.begin();
    auto img = used.begin();
    while (old != history.end() || dyn != translated.end() || img != used.end()) {
        std::uint64_t key = UINT64_MAX;
        if (old != history.end()) key = old->desc;
        if (dyn != translated.end()) key = std::min(key, *dyn);
        if (img != used.end()) key = std::min(key, *img);
        Entry entry{key, 0, 0};
        while (old != history.end() && old->desc == key) entry = *old++;
        while (dyn != translated.end() && *dyn == key) {
            entry = {key, 1, 0};
            ++dyn;
        }
        while (img != used.end() && *img == key) {
            entry.age = 0;  // keep the ever-translated flag
            ++img;
        }
        next.push_back(entry);
    }
    history.swap(next);
}

inline bool write(FILE *f, const Profile &entries, size_t &live_count, size_t &current) {
    std::array<Record, 256> buf{};
    live_count = current = 0;
    for (size_t offset = 0; offset < entries.size(); offset += buf.size()) {
        const size_t n = std::min(buf.size(), entries.size() - offset);
        for (size_t i = 0; i < n; ++i) {
            const auto &e = entries[offset + i];
            buf[i].entry = e;
            live_count += e.flags & 1;
            current += e.age == 0;
        }
        if (std::fwrite(buf.data(), sizeof(Record), n, f) != n) return false;
    }
    return true;
}
}  // namespace a64::live
