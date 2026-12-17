#pragma once

#include <array>
#include <cstddef>
#include <cstdint>

namespace peanuts::runtime {

// Fixed-capacity, allocation-free replay authorization for guest SVC boundaries.
// The executor's processor-slot limit is also 64, so no process can require
// more simultaneous replay tokens than this table can represent.
class GuestSvcReplayGuardTable {
public:
    static constexpr size_t kCapacity = 64;

    bool contains(uint64_t threadId) const noexcept {
        return threadId != 0 && find(threadId) != nullptr;
    }

    bool matches(uint64_t threadId, uint64_t guestPc) const noexcept {
        const Slot* const slot = find(threadId);
        return slot != nullptr && slot->guestPc == guestPc;
    }

    // Update the token for an existing thread, or allocate a free fixed slot.
    // No heap allocation is performed on the SVC dispatch path.
    bool set(uint64_t threadId, uint64_t guestPc) noexcept {
        if (threadId == 0) return false;
        if (Slot* const existing = find(threadId)) {
            existing->guestPc = guestPc;
            return true;
        }
        for (Slot& slot : slots_) {
            if (slot.threadId == 0) {
                slot.threadId = threadId;
                slot.guestPc = guestPc;
                ++size_;
                return true;
            }
        }
        return false;
    }

    // Cooperative yield authorization may only be added once for a thread.
    bool authorize(uint64_t threadId, uint64_t guestPc) noexcept {
        if (threadId == 0 || contains(threadId)) return false;
        return set(threadId, guestPc);
    }

    bool erase(uint64_t threadId) noexcept {
        if (Slot* const slot = find(threadId)) {
            slot->threadId = 0;
            slot->guestPc = 0;
            --size_;
            return true;
        }
        return false;
    }

    size_t size() const noexcept { return size_; }

    void clear() noexcept {
        for (Slot& slot : slots_) slot = {};
        size_ = 0;
    }

private:
    struct Slot {
        uint64_t threadId = 0;
        uint64_t guestPc = 0;
    };

    Slot* find(uint64_t threadId) noexcept {
        if (threadId == 0) return nullptr;
        for (Slot& slot : slots_)
            if (slot.threadId == threadId) return &slot;
        return nullptr;
    }

    const Slot* find(uint64_t threadId) const noexcept {
        if (threadId == 0) return nullptr;
        for (const Slot& slot : slots_)
            if (slot.threadId == threadId) return &slot;
        return nullptr;
    }

    std::array<Slot, kCapacity> slots_{};
    size_t size_ = 0;
};

} // namespace peanuts::runtime
