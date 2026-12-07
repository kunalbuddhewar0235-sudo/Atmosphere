#include "guest_gpu_buffer_snapshot.h"
#include "guest_gpu_memory.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>

using namespace peanuts::gpu;

int main() {
    TegraGpuAddressSpace addressSpace;
    assert(addressSpace.addVaRegion(0x20000000, 0x1000, 8));
    assert(addressSpace.registerMemory(31, 0x4000));
    uint64_t va = 0;
    assert(addressSpace.allocateSpace(4, 0x1000, 0x1000, va));
    assert(addressSpace.mapBufferAt(31, 0x400, 0x2000, va));

    GuestGpuMemory memory;
    std::vector<uint8_t> backing(0x4000, 0);
    for (size_t i = 0; i < 64; ++i) backing[0x440 + i] = static_cast<uint8_t>(i ^ 0x5a);
    const auto firstAllocation = memory.mapAllocation(31, backing.data(), backing.size());
    assert(firstAllocation.ok && firstAllocation.generation != 0);
    TegraGpuBufferValidation validation(addressSpace, &memory);

    GuestGpuBufferSnapshot first{};
    std::string error;
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64, first, error));
    assert(first.memoryHandle == 31);
    assert(first.allocationGeneration == firstAllocation.generation);
    assert(first.allocationOffset == 0x440);
    assert(first.bytes.size() == 64);
    assert(first.bytes[0] == static_cast<uint8_t>(0x5a));
    assert(first.bytes[63] == static_cast<uint8_t>(63 ^ 0x5a));
    assert(first.cacheKey != 0);
    assert(first.contentRevision == firstAllocation.contentRevision);

    // Writes preserve allocation identity but advance content revision so
    // downstream Vulkan caches can refresh stale immutable uploads.
    const uint8_t updatedByte = 0xC3;
    const auto writeReport = memory.writeAllocation(31, 0x440, &updatedByte, 1);
    assert(writeReport.ok);
    assert(writeReport.generation == first.allocationGeneration);
    assert(writeReport.contentRevision > first.contentRevision);
    GuestGpuBufferSnapshot updatedContents{};
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64,
                                     updatedContents, error));
    assert(updatedContents.cacheKey == first.cacheKey);
    assert(updatedContents.allocationGeneration == first.allocationGeneration);
    assert(updatedContents.contentRevision == writeReport.contentRevision);
    assert(updatedContents.bytes[0] == updatedByte);
    assert(first.bytes[0] == static_cast<uint8_t>(0x5a));

    GuestGpuBufferSnapshot sameRange{};
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64, sameRange, error));
    assert(first.cacheKey == sameRange.cacheKey);

    GuestGpuBufferSnapshot differentRange{};
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x80, 64, differentRange, error));
    assert(first.cacheKey != differentRange.cacheKey);

    // A handle reused after free is a new allocation lifetime and must not hit
    // the old Vulkan snapshot cache entry, even when handle/offset/size match.
    assert(memory.unmapAllocation(31).ok);
    std::vector<uint8_t> replacement(0x4000, 0xA5);
    const auto replacementAllocation = memory.mapAllocation(31, replacement.data(), replacement.size());
    assert(replacementAllocation.ok);
    assert(replacementAllocation.generation != firstAllocation.generation);
    GuestGpuBufferSnapshot replacementSnapshot{};
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64,
                                     replacementSnapshot, error));
    assert(replacementSnapshot.allocationGeneration == replacementAllocation.generation);
    assert(replacementSnapshot.cacheKey != first.cacheKey);
    assert(replacementSnapshot.bytes[0] == 0xA5);
    assert(first.bytes[0] == static_cast<uint8_t>(0x5a)); // old immutable snapshot survives

    GuestGpuBufferSnapshot unchanged{};
    assert(!snapshotMappedGuestBuffer(addressSpace, validation, va + 0x1ff0, 32, unchanged, error));
    assert(error == "guestGpuSnapshotUnmappedOrCrossMapping");
    assert(!snapshotMappedGuestBuffer(addressSpace, validation, va, 0, unchanged, error));
    assert(error == "emptyGuestGpuSnapshot");

    GuestGpuMemory missingMemory;
    TegraGpuBufferValidation missingValidation(addressSpace, &missingMemory);
    assert(!snapshotMappedGuestBuffer(addressSpace, missingValidation, va + 0x40, 64, unchanged, error));
    assert(error.find("guestGpuSnapshotReadFailed:guestGpuAllocationNotFound") == 0);

    assert(memory.unmapAllocation(31).ok);
    assert(!snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64, unchanged, error));
    assert(error.find("guestGpuSnapshotReadFailed:guestGpuAllocationNotFound") == 0);

    std::cout << "Guest GPU buffer snapshot lifetime tests: PASS\n";
}
