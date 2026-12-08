#include "guest_gpu_allocation_owner.h"
#include "guest_gpu_buffer_snapshot.h"
#include "tegra_gpu_buffer_validation.h"

#include <array>
#include <cassert>
#include <chrono>
#include <cstdint>
#include <future>
#include <iostream>
#include <string>
#include <thread>
#include <utility>

using namespace peanuts::gpu;

int main() {
    TegraGpuAddressSpace addressSpace;
    GuestGpuMemory memory;
    GuestGpuAllocationOwner owner(addressSpace, memory);
    assert(addressSpace.addVaRegion(0x70000000, 0x1000, 2));

    // If metadata registration fails after backing creation, the owner
    // rolls back the newly allocated bytes and does not retain a half-owner.
    assert(addressSpace.registerMetadataMemory(99, 0x100));
    std::array<uint8_t, 16> rejectedBytes{};
    uint64_t rejectedGeneration = 0;
    std::string error;
    assert(!owner.createAllocation(99, rejectedBytes.data(), rejectedBytes.size(),
                                   rejectedGeneration, error));
    assert(error.find("ownedGpuAllocationRegistration:duplicateMemoryHandle") == 0);
    assert(rejectedGeneration == 0);
    assert(owner.allocationCount() == 0);
    assert(memory.mappedBytes() == 0);
    assert(addressSpace.unregisterMemory(99));

    uint64_t firstVa = 0;
    uint64_t secondVa = 0;
    assert(addressSpace.allocateSpace(1, 0x1000, 0x1000, firstVa));
    assert(addressSpace.allocateSpace(1, 0x1000, 0x1000, secondVa));

    std::array<uint8_t, 0x1000> original{};
    original.fill(0x36);
    uint64_t firstGeneration = 0;
    assert(owner.createAllocation(41, original.data(), original.size(),
                                  firstGeneration, error));
    assert(firstGeneration != 0);
    assert(owner.allocationGeneration(41) == firstGeneration);
    assert(owner.allocationCount() == 1);

    assert(owner.mapBufferAt(41, 0, 0x800, firstVa, error));
    assert(owner.mapBufferAt(41, 0x800, 0x800, secondVa, error));
    assert(addressSpace.mappingCount() == 2);

    // An overlapping third mapping is rejected without losing the two
    // successfully tracked mappings.
    assert(!owner.mapBufferAt(41, 0x100, 0x100, firstVa + 0x100, error));
    assert(error.find("ownedGpuAllocationMap:gpuVaMappingOverlap") == 0);
    assert(addressSpace.mappingCount() == 2);

    GuestGpuBufferSnapshot beforeRetire{};
    assert(owner.snapshotMappedBuffer(firstVa + 0x20, 16, beforeRetire, error));
    assert(beforeRetire.allocationGeneration == firstGeneration);
    assert(beforeRetire.bytes.size() == 16);
    assert(beforeRetire.bytes.front() == 0x36);

    // Owner writes and snapshots share the allocation transaction lock.
    // The new snapshot sees the incremented revision while the earlier
    // immutable snapshot keeps its original contents.
    std::array<uint8_t, 16> changedBytes{};
    changedBytes.fill(0xA9);
    assert(owner.writeAllocation(41, 0x20, changedBytes.data(),
                                 changedBytes.size(), error));
    GuestGpuBufferSnapshot afterWrite{};
    assert(owner.snapshotMappedBuffer(firstVa + 0x20, changedBytes.size(),
                                      afterWrite, error));
    assert(afterWrite.allocationGeneration == firstGeneration);
    assert(afterWrite.contentRevision > beforeRetire.contentRevision);
    assert(afterWrite.bytes.front() == 0xA9);
    assert(beforeRetire.bytes.front() == 0x36);

    // Hold a read lease while the owner retires the allocation. Retirement
    // must first remove every VA mapping and unregister metadata, then block
    // on the backing-store lock until the pinned reader releases its lease.
    GuestGpuMemory::AllocationReadLease pinned;
    std::string leaseError;
    assert(memory.acquireAllocationReadLease(41, firstGeneration, pinned, leaseError));
    auto retirement = std::async(std::launch::async, [&] {
        std::string retireError;
        const bool ok = owner.retireAllocation(41, retireError);
        return std::make_pair(ok, retireError);
    });
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(2);
    while (addressSpace.mappingCount() != 0 &&
           std::chrono::steady_clock::now() < deadline) {
        std::this_thread::yield();
    }
    assert(addressSpace.mappingCount() == 0);
    assert(retirement.wait_for(std::chrono::milliseconds(30)) ==
           std::future_status::timeout);

    pinned = GuestGpuMemory::AllocationReadLease{};
    const auto retired = retirement.get();
    assert(retired.first);
    assert(retired.second.empty());
    assert(owner.allocationCount() == 0);
    assert(owner.allocationGeneration(41) == 0);

    // Reusing the same numeric handle receives a new generation. The owner
    // registers that exact generation and maps only the replacement bytes.
    std::array<uint8_t, 0x1000> replacement{};
    replacement.fill(0xC7);
    uint64_t replacementGeneration = 0;
    assert(owner.createAllocation(41, replacement.data(), replacement.size(),
                                  replacementGeneration, error));
    assert(replacementGeneration > firstGeneration);
    assert(owner.mapBufferAt(41, 0, 0x800, firstVa, error));
    GuestGpuBufferSnapshot afterReuse{};
    assert(owner.snapshotMappedBuffer(firstVa + 0x20, 16, afterReuse, error));
    assert(afterReuse.allocationGeneration == replacementGeneration);
    assert(afterReuse.identity.allocationGeneration == replacementGeneration);
    assert(afterReuse.bytes.front() == 0xC7);
    assert(beforeRetire.bytes.front() == 0x36);

    assert(owner.clear(error));
    assert(error.empty());
    assert(owner.allocationCount() == 0);
    assert(addressSpace.mappingCount() == 0);
    assert(memory.mappedBytes() == 0);
    // Metadata-only fixture mappings must never be snapshotted as backed
    // guest resources because they have no allocation generation or bytes.
    assert(addressSpace.registerMetadataMemory(99, 0x100));
    assert(addressSpace.mapBufferAt(99, 0, 16, secondVa));
    GuestGpuBufferSnapshot metadataSnapshot{};
    assert(!owner.snapshotMappedBuffer(secondVa, 16, metadataSnapshot, error));
    assert(error == "ownedGpuSnapshotMetadataOnlyMapping");
    assert(addressSpace.unmapBuffer(secondVa));
    assert(addressSpace.unregisterMemory(99));

    assert(addressSpace.freeSpace(firstVa, 1, 0x1000));
    assert(addressSpace.freeSpace(secondVa, 1, 0x1000));

    std::cout << "Guest GPU allocation owner lifecycle tests: PASS\\n";
}
