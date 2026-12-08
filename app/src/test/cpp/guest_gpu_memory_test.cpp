#include "guest_gpu_memory.h"
#include <cassert>
#include <array>
#include <atomic>
#include <algorithm>
#include <iterator>
#include <vector>
#include <utility>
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

    // Expected-generation mutations must reject a recycled handle before
    // touching or removing the replacement allocation.
    const auto oldIdentity = memory.mapAllocation(79, allocationBytes,
                                                   sizeof(allocationBytes));
    assert(oldIdentity.ok && oldIdentity.generation != 0);
    assert(memory.unmapAllocation(79, oldIdentity.generation).ok);
    const auto replacementIdentity = memory.mapAllocation(79, second, sizeof(second));
    assert(replacementIdentity.ok &&
           replacementIdentity.generation > oldIdentity.generation);
    const uint8_t stalePatch = 0xEE;
    const auto staleWrite = memory.writeAllocation(
        79, 0, &stalePatch, 1, oldIdentity.generation);
    assert(!staleWrite.ok &&
           staleWrite.error == "guestGpuAllocationGenerationMismatch");
    const auto staleUnmap = memory.unmapAllocation(79, oldIdentity.generation);
    assert(!staleUnmap.ok &&
           staleUnmap.error == "guestGpuAllocationGenerationMismatch");
    uint8_t replacementBytes[2] = {};
    const auto replacementRead = memory.readAllocation(
        79, 0, replacementBytes, sizeof(replacementBytes));
    assert(replacementRead.ok && replacementBytes[0] == second[0] &&
           replacementBytes[1] == second[1]);
    assert(memory.unmapAllocation(79, replacementIdentity.generation).ok);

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
    // Stress concurrent lease acquisition/read against allocation destruction
    // and same-handle recreation. Every successful lease must observe one
    // complete generation and its matching immutable byte pattern.
    {
        GuestGpuMemory stressed;
        std::array<uint8_t, 256> patternA{}, patternB{};
        patternA.fill(0x3C);
        patternB.fill(0xC3);
        assert(stressed.mapAllocation(91, patternA.data(), patternA.size()).ok);
        std::atomic<bool> start{false};
        std::atomic<bool> failed{false};
        std::atomic<uint32_t> reads{0};
        std::atomic<uint32_t> readersReady{0};
        std::vector<std::thread> readers;
        for (int readerIndex = 0; readerIndex < 4; ++readerIndex) {
            readers.emplace_back([&] {
                readersReady.fetch_add(1, std::memory_order_release);
                while (!start.load(std::memory_order_acquire)) std::this_thread::yield();
                for (int iteration = 0; iteration < 2500; ++iteration) {
                    GuestGpuMemory::AllocationReadLease lease;
                    std::string leaseError;
                    if (!stressed.acquireAllocationReadLease(91, 0, lease, leaseError)) {
                        if (leaseError != "guestGpuAllocationNotFound")
                            failed.store(true, std::memory_order_relaxed);
                        continue;
                    }
                    std::array<uint8_t, 256> observed{};
                    const auto report = lease.read(0, observed.data(), observed.size());
                    const uint8_t expected = observed.front();
                    if (!report.ok || (expected != 0x3C && expected != 0xC3) ||
                        !std::all_of(observed.begin(), observed.end(),
                            [expected](uint8_t value) { return value == expected; }) ||
                        report.generation != lease.generation()) {
                        failed.store(true, std::memory_order_relaxed);
                        return;
                    }
                    ++reads;
                }
            });
        }
        std::thread lifecycle([&] {
            start.store(true, std::memory_order_release);
            while (readersReady.load(std::memory_order_acquire) != 4 ||
                   reads.load(std::memory_order_acquire) == 0) std::this_thread::yield();
            for (int iteration = 0; iteration < 500; ++iteration) {
                const auto removedAllocation = stressed.unmapAllocation(91);
                if (!removedAllocation.ok) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
                const auto& pattern = (iteration & 1) ? patternA : patternB;
                const auto recreated = stressed.mapAllocation(91, pattern.data(), pattern.size());
                if (!recreated.ok || recreated.generation <= removedAllocation.generation) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
            }
        });
        lifecycle.join();
        for (auto& reader : readers) reader.join();
        assert(!failed.load());
        assert(reads.load() > 0);
        assert(stressed.unmapAllocation(91).ok);
    }

    // A lease must keep its mutex and allocation alive after the wrapper
    // that created it has been destroyed.
    {
        GuestGpuMemory::AllocationReadLease survivingLease;
        uint64_t expectedGeneration = 0;
        {
            auto owner = std::make_unique<GuestGpuMemory>();
            const auto created = owner->mapAllocation(
                93, allocationBytes, sizeof(allocationBytes));
            assert(created.ok);
            expectedGeneration = created.generation;
            std::string leaseError;
            assert(owner->acquireAllocationReadLease(
                93, expectedGeneration, survivingLease, leaseError));
        }
        assert(survivingLease);
        uint8_t survivingBytes[4] = {};
        const auto survivingRead = survivingLease.read(
            0, survivingBytes, sizeof(survivingBytes));
        assert(survivingRead.ok);
        assert(survivingRead.generation == expectedGeneration);
        assert(std::equal(std::begin(allocationBytes), std::end(allocationBytes),
                          std::begin(survivingBytes)));
        survivingLease = GuestGpuMemory::AllocationReadLease{};
        assert(!survivingLease);
    }

    // Move assignment between leases backed by different owners must unlock
    // the destination before releasing its old shared state.
    {
        auto firstOwner = std::make_unique<GuestGpuMemory>();
        auto secondOwner = std::make_unique<GuestGpuMemory>();
        const uint8_t firstValue[] = {0x19, 0x29};
        const uint8_t secondValue[] = {0x39, 0x49};
        assert(firstOwner->mapAllocation(94, firstValue, sizeof(firstValue)).ok);
        assert(secondOwner->mapAllocation(95, secondValue, sizeof(secondValue)).ok);
        GuestGpuMemory::AllocationReadLease destinationLease;
        GuestGpuMemory::AllocationReadLease sourceLease;
        std::string leaseError;
        assert(firstOwner->acquireAllocationReadLease(94, 0, destinationLease, leaseError));
        assert(secondOwner->acquireAllocationReadLease(95, 0, sourceLease, leaseError));
        destinationLease = std::move(sourceLease);
        firstOwner.reset();
        secondOwner.reset();
        uint8_t movedBytes[2] = {};
        const auto movedRead = destinationLease.read(0, movedBytes, sizeof(movedBytes));
        assert(movedRead.ok && movedBytes[0] == 0x39 && movedBytes[1] == 0x49);
        destinationLease = GuestGpuMemory::AllocationReadLease{};
    }

    // clear() must wait for all active read leases before destroying storage.
    {
        GuestGpuMemory clearing;
        assert(clearing.mapAllocation(92, allocationBytes, sizeof(allocationBytes)).ok);
        GuestGpuMemory::AllocationReadLease lease;
        std::string leaseError;
        assert(clearing.acquireAllocationReadLease(92, 0, lease, leaseError));
        auto clearStarted = std::make_shared<std::promise<void>>();
        auto started = clearStarted->get_future();
        auto clearTask = std::async(std::launch::async, [&clearing, clearStarted] {
            clearStarted->set_value();
            clearing.clear();
        });
        started.wait();
        assert(clearTask.wait_for(std::chrono::milliseconds(30)) == std::future_status::timeout);
        uint8_t stillPinned[4] = {};
        const auto pinned = lease.read(0, stillPinned, sizeof(stillPinned));
        assert(pinned.ok && stillPinned[0] == allocationBytes[0]);
        lease = GuestGpuMemory::AllocationReadLease{};
        clearTask.get();
        assert(clearing.mappedBytes() == 0);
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
