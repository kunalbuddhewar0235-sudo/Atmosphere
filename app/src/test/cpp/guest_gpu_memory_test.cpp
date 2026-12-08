#include "guest_gpu_memory.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <future>
#include <memory>
#include <chrono>
#include <thread>
using peanuts::gpu::GuestGpuMemory;
int main() {
    GuestGpuMemory memory;
    const uint8_t first[] = {0x10, 0x20, 0x30, 0x40};
    const uint8_t second[] = {0xAA, 0xBB};
    const uint8_t patch[] = {0x55, 0x66};
    auto mapped = memory.map(0x1000, first, sizeof(first));
    assert(mapped.ok && mapped.bytes == 4);
    assert(memory.regionCount() == 1 && memory.mappedBytes() == 4);
    auto written = memory.write(0x1001, patch, sizeof(patch));
    assert(written.ok && written.bytes == sizeof(patch));
    uint8_t output[3] = {};
    auto read = memory.read(0x1001, output, sizeof(output));
    assert(read.ok && read.bytes == 3);
    assert(output[0] == 0x55 && output[1] == 0x66 && output[2] == 0x40);
    auto overlap = memory.map(0x1002, second, sizeof(second));
    assert(!overlap.ok && overlap.error == "overlappingGuestGpuRegion");
    auto adjacent = memory.map(0x1004, second, sizeof(second));
    assert(adjacent.ok);
    uint8_t cross[2] = {};
    auto crossing = memory.read(0x1003, cross, sizeof(cross));
    assert(!crossing.ok && crossing.error == "guestGpuReadUnmappedOrCrossRegion");
    auto crossWrite = memory.write(0x1003, patch, sizeof(patch));
    assert(!crossWrite.ok && crossWrite.error == "guestGpuWriteUnmappedOrCrossRegion");
    uint8_t unchanged = 0;
    auto verifyNoPartialWrite = memory.read(0x1003, &unchanged, 1);
    assert(verifyNoPartialWrite.ok && unchanged == 0x40);
    auto nullSource = memory.map(0x2000, nullptr, 1);
    assert(!nullSource.ok && nullSource.error == "nullGuestMemorySource");
    auto nullWrite = memory.write(0x1000, nullptr, 1);
    assert(!nullWrite.ok && nullWrite.error == "nullGuestMemorySource");
    auto empty = memory.map(0x2000, first, 0);
    assert(!empty.ok && empty.error == "invalidGuestGpuRange");
    auto overLimit = memory.map(peanuts::gpu::kGuestGpuAddressLimit - 1, first, 4);
    assert(!overLimit.ok && overLimit.error == "invalidGuestGpuRange");
    auto invalidWrite = memory.write(peanuts::gpu::kGuestGpuAddressLimit - 1, patch, sizeof(patch));
    assert(!invalidWrite.ok && invalidWrite.error == "invalidGuestGpuWriteRange");
    auto unmapped = memory.read(0x3000, output, 1);
    assert(!unmapped.ok);
    auto unmappedWrite = memory.write(0x3000, patch, 1);
    assert(!unmappedWrite.ok);
    auto removed = memory.unmap(0x1000);
    assert(removed.ok && removed.bytes == 4);
    auto missing = memory.unmap(0x1000);
    assert(!missing.ok && missing.error == "guestGpuRegionNotFound");
    // Handle-backed allocation reads are independent of guest-VA regions.
    const uint8_t allocationBytes[] = {0x02, 0x05, 0x01, 0x00};
    auto allocation = memory.mapAllocation(77, allocationBytes, sizeof(allocationBytes));
    assert(allocation.ok && allocation.bytes == sizeof(allocationBytes));
    assert(allocation.generation != 0 && allocation.contentRevision != 0);
    const uint8_t allocationPatch = 0x7F;
    const auto allocationWrite = memory.writeAllocation(77, 0, &allocationPatch, 1);
    assert(allocationWrite.ok);
    assert(allocationWrite.generation == allocation.generation);
    assert(allocationWrite.contentRevision > allocation.contentRevision);
    uint8_t allocationRead[3] = {};
    auto allocationReadReport = memory.readAllocation(77, 0, allocationRead, sizeof(allocationRead));
    assert(allocationReadReport.ok && allocationRead[0] == 0x7F &&
           allocationRead[1] == 0x05 && allocationRead[2] == 0x01);
    auto allocationBounds = memory.readAllocation(77, 3, allocationRead, 2);
    assert(!allocationBounds.ok && allocationBounds.error == "guestGpuAllocationReadOutOfBounds");

    // A pinned read lease prevents unmap and handle reuse until the reader
    // releases the allocation. Use an isolated handle so this test cannot
    // disturb the existing handle-77 duplicate-registration assertions.
    {
        const auto leaseAllocation = memory.mapAllocation(78, allocationBytes,
                                                           sizeof(allocationBytes));
        assert(leaseAllocation.ok);
        GuestGpuMemory::AllocationReadLease lease;
        std::string leaseError;
        assert(memory.acquireAllocationReadLease(78, leaseAllocation.generation,
                                                  lease, leaseError));
        assert(lease && lease.handle() == 78);
        assert(lease.generation() == leaseAllocation.generation);
        assert(lease.contentRevision() == leaseAllocation.contentRevision);
        uint8_t pinnedBytes[2] = {};
        const auto pinnedRead = lease.read(0, pinnedBytes, sizeof(pinnedBytes));
        assert(pinnedRead.ok && pinnedBytes[0] == allocationBytes[0] &&
               pinnedBytes[1] == allocationBytes[1]);
        auto unmapStarted = std::make_shared<std::promise<void>>();
        auto started = unmapStarted->get_future();
        auto unmap = std::async(std::launch::async, [&memory, unmapStarted] {
            unmapStarted->set_value();
            return memory.unmapAllocation(78);
        });
        started.wait();
        assert(unmap.wait_for(std::chrono::milliseconds(30)) == std::future_status::timeout);
        lease = GuestGpuMemory::AllocationReadLease{};
        const auto pinnedUnmap = unmap.get();
        assert(pinnedUnmap.ok && pinnedUnmap.generation == leaseAllocation.generation);
        const auto reused = memory.mapAllocation(78, allocationBytes, sizeof(allocationBytes));
        assert(reused.ok && reused.generation != leaseAllocation.generation);
        GuestGpuMemory::AllocationReadLease staleLease;
        assert(!memory.acquireAllocationReadLease(78, leaseAllocation.generation,
                                                   staleLease, leaseError));
        assert(leaseError == "guestGpuAllocationGenerationMismatch");
        assert(memory.unmapAllocation(78).ok);
    }
    auto allocationDuplicate = memory.mapAllocation(77, allocationBytes, sizeof(allocationBytes));
    assert(!allocationDuplicate.ok && allocationDuplicate.error == "duplicateGuestGpuAllocationHandle");
    auto allocationRemoved = memory.unmapAllocation(77);
    assert(allocationRemoved.ok && allocationRemoved.bytes == sizeof(allocationBytes));
    auto allocationMissing = memory.readAllocation(77, 0, allocationRead, 1);
    assert(!allocationMissing.ok && allocationMissing.error == "guestGpuAllocationNotFound");
    memory.clear();
    assert(memory.regionCount() == 0 && memory.mappedBytes() == 0);

    // The total budget includes both address-mapped regions and handle-backed
    // allocations; neither API may independently exceed the shared limit.
    {
        GuestGpuMemory bounded(8);
        assert(bounded.maxBytes() == 8);
        auto region = bounded.map(0x4000, first, sizeof(first));
        assert(region.ok && bounded.mappedBytes() == 4);
        auto allocation = bounded.mapAllocation(88, first, sizeof(first));
        assert(allocation.ok && bounded.mappedBytes() == 8);
        auto regionOverflow = bounded.map(0x5000, second, 1);
        assert(!regionOverflow.ok && regionOverflow.error == "guestGpuMemoryBudgetExceeded");
        auto allocationOverflow = bounded.mapAllocation(89, second, 1);
        assert(!allocationOverflow.ok && allocationOverflow.error == "guestGpuMemoryBudgetExceeded");
        assert(bounded.mappedBytes() == 8);
        auto allocationReleased = bounded.unmapAllocation(88);
        assert(allocationReleased.ok && bounded.mappedBytes() == 4);
        auto regionAdded = bounded.map(0x5000, second, sizeof(second));
        assert(regionAdded.ok && bounded.mappedBytes() == 6);
        bounded.clear();
        assert(bounded.mappedBytes() == 0);
    }
    std::cout << "Guest GPU memory synchronization tests: PASS\n";
}
