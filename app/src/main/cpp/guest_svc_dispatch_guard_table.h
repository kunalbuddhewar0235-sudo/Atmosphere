#pragma once

#include <array>
#include <cstddef>
#include <cstdint>

namespace peanuts::runtime {

// The executor owns at most 64 processor slots. SVC replay protection therefore
// uses fixed storage rather than allocating an unordered_map node at every
// handled/blocking service boundary.
class GuestSvcDispatchGuardTable {
public:
    static constexpr size_t Capacity = 64;

    bool lookup(uint64_t threadId, uint64_t& guestPc) const {
        if (threadId == 0) return false;
        for (const auto& entry : entries_) {
            if (entry.threadId == threadId) {
                guestPc = entry.guestPc;
                return true;
            }
        }
        return false;
    }

    bool remember(uint64_t threadId, uint64_t guestPc) {
        if (threadId == 0) return false;
        for (auto& entry : entries_) {
            if (entry.threadId == threadId) {
                entry.guestPc = guestPc;
                return true;
            }
        }
        for (auto& entry : entries_) {
            if (entry.threadId == 0) {
                entry.threadId = threadId;
                entry.guestPc = guestPc;
                ++size_;
                return true;
            }
        }
        return false;
    }

    bool erase(uint64_t threadId) {
        if (threadId == 0) return false;
        for (auto& entry : entries_) {
            if (entry.threadId == threadId) {
                entry = {};
                --size_;
                return true;
            }
        }
        return false;
    }

    void clear() {
        entries_.fill(Entry{});
        size_ = 0;
    }

    size_t size() const { return size_; }

private:
    struct Entry {
        uint64_t threadId = 0;
        uint64_t guestPc = 0;
    };

    std::array<Entry, Capacity> entries_{};
    size_t size_ = 0;
};

} // namespace peanuts::runtime
