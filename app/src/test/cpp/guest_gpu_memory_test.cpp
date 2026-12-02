#include "guest_gpu_memory.h"
#include <cassert>
#include <cstdint>
#include <iostream>
using peanuts::gpu::GuestGpuMemory;

int main() {
    GuestGpuMemory memory;
    const uint8_t first[] = {0x10, 0x20, 0x30, 0x40};
    const uint8_t second[] = {0xAA, 0xBB};

    auto mapped = memory.map(0x1000, first, sizeof(first));
    assert(mapped.ok && mapped.bytes == 4);
    assert(memory.regionCount() == 1 && memory.mappedBytes() == 4);

    uint8_t output[3] = {};
    auto read = memory.read(0x1001, output, sizeof(output));
    assert(read.ok && read.bytes == 3);
    assert(output[0] == 0x20 && output[1] == 0x30 && output[2] == 0x40);

    auto overlap = memory.map(0x1002, second, sizeof(second));
    assert(!overlap.ok && overlap.error == "overlappingGuestGpuRegion");
    auto adjacent = memory.map(0x1004, second, sizeof(second));
    assert(adjacent.ok);

    uint8_t cross[2] = {};
    auto crossing = memory.read(0x1003, cross, sizeof(cross));
    assert(!crossing.ok && crossing.error == "guestGpuReadUnmappedOrCrossRegion");

    auto nullSource = memory.map(0x2000, nullptr, 1);
    assert(!nullSource.ok && nullSource.error == "nullGuestMemorySource");
    auto empty = memory.map(0x2000, first, 0);
    assert(!empty.ok && empty.error == "invalidGuestGpuRange");
    auto overLimit = memory.map(peanuts::gpu::kGuestGpuAddressLimit - 1, first, 4);
    assert(!overLimit.ok && overLimit.error == "invalidGuestGpuRange");

    auto unmapped = memory.read(0x3000, output, 1);
    assert(!unmapped.ok);
    auto removed = memory.unmap(0x1000);
    assert(removed.ok && removed.bytes == 4);
    auto missing = memory.unmap(0x1000);
    assert(!missing.ok && missing.error == "guestGpuRegionNotFound");

    memory.clear();
    assert(memory.regionCount() == 0 && memory.mappedBytes() == 0);
    std::cout << "Guest GPU address-space tests: PASS (11 assertions groups)\\n";
}
