#include "guest_thread_local_region_registry.h"

#include <cassert>
#include <cstdint>
#include <unordered_set>

using peanuts::cpu::GuestAddressSpace;
using peanuts::cpu::GuestCompareWriteResult;
using peanuts::runtime::GuestThreadLocalRegionRegistry;

class FaultInjectingTlsAddressSpace final : public GuestAddressSpace {
public:
    bool read(uint64_t, uint8_t*, size_t) override { return false; }
    bool write(uint64_t, const uint8_t*, size_t) override { return false; }
    GuestCompareWriteResult compareWrite(
        uint64_t, const uint8_t*, const uint8_t*, size_t) override {
        return GuestCompareWriteResult::InvalidRange;
    }
    bool fetchCode(uint64_t, uint32_t&) override { return false; }

    bool allocateThreadLocalRegion(uint64_t& outAddress) override {
        outAddress = nextAddress_;
        nextAddress_ += 0x200;
        return allocated_.insert(outAddress).second;
    }

    bool releaseThreadLocalRegion(uint64_t address) override {
        ++releaseAttempts_;
        if (address == failingAddress_ && failuresRemaining_ != 0) {
            --failuresRemaining_;
            return false;
        }
        return allocated_.erase(address) == 1;
    }

    void failAddress(uint64_t address, size_t attempts) {
        failingAddress_ = address;
        failuresRemaining_ = attempts;
    }

    bool isAllocated(uint64_t address) const {
        return allocated_.count(address) != 0;
    }

    size_t allocatedCount() const { return allocated_.size(); }
    size_t releaseAttempts() const { return releaseAttempts_; }

private:
    uint64_t nextAddress_ = 0x7000000000ull;
    uint64_t failingAddress_ = 0;
    size_t failuresRemaining_ = 0;
    size_t releaseAttempts_ = 0;
    std::unordered_set<uint64_t> allocated_;
};

int main() {
    FaultInjectingTlsAddressSpace memory;
    GuestThreadLocalRegionRegistry registry;

    uint64_t addressA = 0;
    uint64_t addressB = 0;
    assert(memory.allocateThreadLocalRegion(addressA));
    assert(memory.allocateThreadLocalRegion(addressB));
    assert(addressA != 0 && addressB != 0 && addressA != addressB);
    assert(registry.track(1, addressA));
    assert(registry.track(2, addressB));
    assert(!registry.track(1, addressB));
    assert(!registry.track(0, 0x7000000400ull));
    assert(!registry.track(3, 0));

    // The production path reserves map storage before allocating guest TLS.
    // This verifies the reservation can be completed without a post-allocation
    // host allocation and can be cancelled if the allocator returns no region.
    uint64_t reservedAddress = 0;
    assert(memory.allocateThreadLocalRegion(reservedAddress));
    assert(registry.reserve(5));
    assert(!registry.reserve(5));
    assert(!registry.setAddress(5, 0));
    assert(registry.setAddress(5, reservedAddress));
    assert(registry.release(5, memory));
    assert(registry.reserve(6));
    assert(registry.cancelReservation(6));
    assert(!registry.contains(6));
    assert(registry.size() == 2);

    // A failed release must not erase the only retry record.
    memory.failAddress(addressA, 1);
    assert(!registry.release(1, memory));
    assert(registry.contains(1));
    assert(registry.size() == 2);
    assert(registry.pendingCount() == 1);
    assert(memory.isAllocated(addressA));

    // A subsequent thread-creation retry can release only the pending entry;
    // the still-live sibling TLR remains untouched.
    assert(registry.retryPending(memory) == 1);
    assert(!registry.contains(1));
    assert(registry.contains(2));
    assert(registry.size() == 1);
    assert(registry.pendingCount() == 0);
    assert(!memory.isAllocated(addressA));
    assert(memory.isAllocated(addressB));

    // Terminal release tries every region, retaining only failures so a
    // repeated shutdown/reap can finish cleanup after a transient error.
    uint64_t addressC = 0;
    uint64_t addressD = 0;
    assert(memory.allocateThreadLocalRegion(addressC));
    assert(memory.allocateThreadLocalRegion(addressD));
    assert(registry.track(3, addressC));
    assert(registry.track(4, addressD));
    memory.failAddress(addressC, 1);
    assert(!registry.releaseAll(memory));
    assert(registry.size() == 1);
    assert(registry.pendingCount() == 1);
    assert(registry.contains(3) || registry.contains(4));
    assert(registry.retryPending(memory) == 1);
    assert(registry.size() == 0);
    assert(registry.pendingCount() == 0);
    assert(memory.allocatedCount() == 0);

    // Repeated transient release failures cannot grow a hidden orphan list:
    // each failed record remains enumerable and is removed when retry succeeds.
    constexpr uint64_t kCycles = 256;
    for (uint64_t cycle = 0; cycle < kCycles; ++cycle) {
        uint64_t address = 0;
        assert(memory.allocateThreadLocalRegion(address));
        assert(registry.track(1000 + cycle, address));
        memory.failAddress(address, 1);
        assert(!registry.release(1000 + cycle, memory));
        assert(registry.size() == 1);
        assert(registry.pendingCount() == 1);
        assert(registry.retryPending(memory) == 1);
        assert(registry.size() == 0);
        assert(registry.pendingCount() == 0);
        assert(memory.allocatedCount() == 0);
    }

    // Whole-address-space destruction is the only operation allowed to discard
    // a still-pending record without an individual successful release.
    uint64_t finalAddress = 0;
    assert(memory.allocateThreadLocalRegion(finalAddress));
    assert(registry.track(9000, finalAddress));
    memory.failAddress(finalAddress, 2);
    assert(!registry.release(9000, memory));
    assert(registry.contains(9000));
    registry.clearAfterAddressSpaceDestroyed();
    assert(registry.size() == 0);
    assert(registry.pendingCount() == 0);
    return 0;
}
