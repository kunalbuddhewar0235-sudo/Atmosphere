#pragma once

#include <cstdint>
#include <limits>

namespace peanuts::runtime {

// Monotonic guest thread IDs. Zero is a permanent exhaustion sentinel; IDs
// are never recycled after UINT64_MAX has been issued.
class GuestThreadIdAllocator {
public:
    explicit GuestThreadIdAllocator(uint64_t firstId = 1) noexcept
        : nextId_(firstId) {}

    bool allocate(uint64_t& outId) noexcept {
        outId = 0;
        if (nextId_ == 0) return false;

        outId = nextId_;
        nextId_ = nextId_ == std::numeric_limits<uint64_t>::max()
            ? 0 : nextId_ + 1;
        return true;
    }

    void observe(uint64_t id) noexcept {
        if (id == 0 || nextId_ == 0 || id < nextId_) return;
        nextId_ = id == std::numeric_limits<uint64_t>::max()
            ? 0 : id + 1;
    }

    void reset() noexcept { nextId_ = 1; }
    bool exhausted() const noexcept { return nextId_ == 0; }

private:
    uint64_t nextId_ = 1;
};

} // namespace peanuts::runtime
