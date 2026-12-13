#pragma once

#include "guest_address_space.h"

#include <cstddef>
#include <cstdint>
#include <new>
#include <unordered_map>

namespace peanuts::runtime {

// Owns the executor-side retry records for guest thread-local regions (TLRs).
// A failed release remains indexed and can be retried; callers must clear the
// registry only after the entire owning address space has been destroyed.
class GuestThreadLocalRegionRegistry {
public:
    // Reserve the ownership node before allocating guest memory. This avoids
    // an allocation failure after the address space has already committed a TLR.
    bool reserve(uint64_t threadId) {
        if (threadId == 0) return false;
        try {
            Entry entry{};
            if (addressSpaceIdentity_ != 0) {
                entry.addressSpaceIdentity = addressSpaceIdentity_;
                entry.addressSpaceGeneration = addressSpaceGeneration_;
                entry.identityBound = true;
            }
            return regions_.emplace(threadId, entry).second;
        } catch (const std::bad_alloc&) {
            return false;
        }
    }

    bool reserve(uint64_t threadId,
                 const peanuts::cpu::GuestAddressSpace& memory) {
        if (threadId == 0 || !reconcileEpoch(memory))
            return false;
        try {
            Entry entry{};
            entry.addressSpaceIdentity = memory.lifecycleIdentity();
            entry.addressSpaceGeneration = memory.lifecycleGeneration();
            entry.identityBound = true;
            return regions_.emplace(threadId, entry).second;
        } catch (const std::bad_alloc&) {
            return false;
        }
    }

    bool setAddress(uint64_t threadId, uint64_t address) {
        if (address == 0) return false;
        const auto it = regions_.find(threadId);
        if (it == regions_.end() || it->second.address != 0) return false;
        it->second.address = address;
        return true;
    }

    bool setAddress(uint64_t threadId, uint64_t address,
                    const peanuts::cpu::GuestAddressSpace& memory) {
        if (!reconcileEpoch(memory)) return false;
        const auto it = regions_.find(threadId);
        if (it == regions_.end() || address == 0) return false;
        if (it->second.identityBound &&
            (it->second.addressSpaceIdentity != memory.lifecycleIdentity() ||
             it->second.addressSpaceGeneration != memory.lifecycleGeneration()))
            return false;
        if (it->second.address != 0) return false;
        it->second.address = address;
        return true;
    }

    bool cancelReservation(uint64_t threadId) {
        const auto it = regions_.find(threadId);
        if (it == regions_.end() || it->second.address != 0) return false;
        regions_.erase(it);
        return true;
    }

    bool track(uint64_t threadId, uint64_t address) {
        if (!reserve(threadId)) return false;
        if (setAddress(threadId, address)) return true;
        (void)cancelReservation(threadId);
        return false;
    }

    bool track(uint64_t threadId, uint64_t address,
               const peanuts::cpu::GuestAddressSpace& memory) {
        if (!reserve(threadId, memory)) return false;
        if (setAddress(threadId, address, memory)) return true;
        (void)cancelReservation(threadId);
        return false;
    }

    bool contains(uint64_t threadId) const {
        return regions_.find(threadId) != regions_.end();
    }

    bool release(uint64_t threadId, peanuts::cpu::GuestAddressSpace& memory) {
        if (!reconcileEpoch(memory)) return false;
        const auto it = regions_.find(threadId);
        if (it == regions_.end() || it->second.address == 0) return false;
        if (it->second.identityBound) {
            if (it->second.addressSpaceIdentity != memory.lifecycleIdentity())
                return false; // Never release a same-VA region in another instance.
            if (it->second.addressSpaceGeneration != memory.lifecycleGeneration()) {
                if (it->second.pending) --pendingCount_;
                regions_.erase(it); // clear() already invalidated this allocation.
                return false;
            }
        }
        if (!memory.releaseThreadLocalRegion(it->second.address)) {
            if (!it->second.pending) ++pendingCount_;
            it->second.pending = true;
            return false;
        }
        if (it->second.pending) --pendingCount_;
        regions_.erase(it);
        return true;
    }

    // Retry only failed releases on the thread-creation path. Live TLRs are
    // never touched, and no work is added to the guest execution/frame path.
    size_t retryPending(peanuts::cpu::GuestAddressSpace& memory) {
        if (!reconcileEpoch(memory) || pendingCount_ == 0) return 0;
        size_t released = 0;
        for (auto it = regions_.begin(); it != regions_.end();) {
            if (it->second.identityBound) {
                if (it->second.addressSpaceIdentity != memory.lifecycleIdentity()) {
                    ++it; // Different owner: retain the retry record.
                    continue;
                }
                if (it->second.addressSpaceGeneration != memory.lifecycleGeneration()) {
                    if (it->second.pending) --pendingCount_;
                    it = regions_.erase(it); // The owning clear() invalidated it.
                    ++released;
                    continue;
                }
            }
            if (!it->second.pending || it->second.address == 0) {
                ++it;
                continue;
            }
            if (memory.releaseThreadLocalRegion(it->second.address)) {
                --pendingCount_;
                it = regions_.erase(it);
                ++released;
            } else {
                ++it;
            }
        }
        return released;
    }

    // Terminal cleanup attempts every remaining TLR. Failed entries remain
    // indexed until either a later retry succeeds or the address space dies.
    bool releaseAll(peanuts::cpu::GuestAddressSpace& memory) {
        if (!reconcileEpoch(memory)) return false;
        bool allReleased = true;
        for (auto it = regions_.begin(); it != regions_.end();) {
            if (it->second.identityBound) {
                if (it->second.addressSpaceIdentity != memory.lifecycleIdentity()) {
                    allReleased = false; // Cannot safely touch another instance.
                    ++it;
                    continue;
                }
                if (it->second.addressSpaceGeneration != memory.lifecycleGeneration()) {
                    if (it->second.pending) --pendingCount_;
                    it = regions_.erase(it); // clear() already retired old TLRs.
                    continue;
                }
            }
            if (it->second.address == 0) {
                allReleased = false;
                ++it;
            } else if (memory.releaseThreadLocalRegion(it->second.address)) {
                if (it->second.pending) --pendingCount_;
                it = regions_.erase(it);
            } else {
                if (!it->second.pending) ++pendingCount_;
                it->second.pending = true;
                allReleased = false;
                ++it;
            }
        }
        return allReleased;
    }

    // This is valid only after the entire address space has been destroyed.
    void clearAfterAddressSpaceDestroyed() {
        regions_.clear();
        pendingCount_ = 0;
        addressSpaceIdentity_ = 0;
        addressSpaceGeneration_ = 0;
    }

    size_t size() const { return regions_.size(); }
    size_t pendingCount() const { return pendingCount_; }

private:
    bool reconcileEpoch(const peanuts::cpu::GuestAddressSpace& memory) {
        const uint64_t identity = memory.lifecycleIdentity();
        const uint64_t generation = memory.lifecycleGeneration();
        if (identity == 0 || generation == 0) return false;

        if (addressSpaceIdentity_ == 0) {
            addressSpaceIdentity_ = identity;
            addressSpaceGeneration_ = generation;
            // Legacy unbound reservations are adopted by the first explicit
            // owner that touches them; all production reservations are bound
            // before allocating guest TLS.
            for (auto& entry : regions_) {
                if (!entry.second.identityBound) {
                    entry.second.addressSpaceIdentity = identity;
                    entry.second.addressSpaceGeneration = generation;
                    entry.second.identityBound = true;
                }
            }
            return true;
        }

        if (identity != addressSpaceIdentity_) {
            if (!regions_.empty()) return false;
            addressSpaceIdentity_ = identity;
            addressSpaceGeneration_ = generation;
            return true;
        }

        if (generation != addressSpaceGeneration_) {
            // clear() already destroyed every old mapping and TLS page. Drop
            // old retry records without invoking release on reused guest VAs.
            regions_.clear();
            pendingCount_ = 0;
            addressSpaceGeneration_ = generation;
        }
        return true;
    }

    struct Entry {
        uint64_t address = 0;
        uint64_t addressSpaceIdentity = 0;
        uint64_t addressSpaceGeneration = 0;
        bool identityBound = false;
        bool pending = false;
    };

    std::unordered_map<uint64_t, Entry> regions_;
    size_t pendingCount_ = 0;
    uint64_t addressSpaceIdentity_ = 0;
    uint64_t addressSpaceGeneration_ = 0;
};

} // namespace peanuts::runtime
