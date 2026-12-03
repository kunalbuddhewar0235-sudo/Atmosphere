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
    assert(memory.mapAllocation(31, backing.data(), backing.size()).ok);
    TegraGpuBufferValidation validation(addressSpace, &memory);

    GuestGpuBufferSnapshot first{};
    std::string error;
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64, first, error));
    assert(first.memoryHandle == 31);
    assert(first.allocationOffset == 0x440);
    assert(first.bytes.size() == 64);
    assert(first.bytes[0] == static_cast<uint8_t>(0x5a));
    assert(first.bytes[63] == static_cast<uint8_t>(63 ^ 0x5a));
    assert(first.cacheKey != 0);

    GuestGpuBufferSnapshot sameRange{};
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64, sameRange, error));
    assert(first.cacheKey == sameRange.cacheKey);

    GuestGpuBufferSnapshot differentRange{};
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x80, 64, differentRange, error));
    assert(first.cacheKey != differentRange.cacheKey);

    GuestGpuBufferSnapshot unchanged{};
    assert(!snapshotMappedGuestBuffer(addressSpace, validation, va + 0x1ff0, 32, unchanged, error));
    assert(error == "guestGpuSnapshotUnmappedOrCrossMapping");
    assert(!snapshotMappedGuestBuffer(addressSpace, validation, va, 0, unchanged, error));
    assert(error == "emptyGuestGpuSnapshot");

    GuestGpuMemory missingMemory;
    TegraGpuBufferValidation missingValidation(addressSpace, &missingMemory);
    assert(!snapshotMappedGuestBuffer(addressSpace, missingValidation, va + 0x40, 64, unchanged, error));
    assert(error.find("guestGpuSnapshotReadFailed:guestGpuAllocationNotFound") == 0);

    std::cout << "Guest GPU buffer snapshot tests: PASS\n";
}
