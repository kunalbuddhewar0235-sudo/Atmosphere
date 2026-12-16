#include "guest_gpu_memory.h"
#include "tegra_gpu_address_space.h"
#include "tegra_gpu_buffer_validation.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <string>

int main() {
    using namespace peanuts::gpu;
    TegraGpuAddressSpace addressSpace;
    GuestGpuMemory memory;
    assert(addressSpace.addVaRegion(0x71000000, 0x1000, 1));

    std::array<uint8_t, 0x1000> oldBytes{};
    oldBytes.fill(0x35);
    const auto oldAllocation =
        memory.mapAllocation(77, oldBytes.data(), oldBytes.size());
    assert(oldAllocation.ok && oldAllocation.generation != 0);
    assert(addressSpace.registerMemory(77, oldBytes.size(),
                                       oldAllocation.generation));
    uint64_t gpuVa = 0;
    assert(addressSpace.allocateSpace(1, 0x1000, 0x1000, gpuVa));
    assert(addressSpace.mapBufferAt(77, 0, oldBytes.size(), gpuVa));

    TegraGpuAddressSpace::ResolvedMapping oldResolution{};
    assert(addressSpace.resolve(gpuVa + 0x20, 16, oldResolution));
    assert(oldResolution.memoryHandle == 77);
    assert(oldResolution.allocationGeneration == oldAllocation.generation);

    // Retire the mapping and backing allocation, then reuse both the numeric
    // handle and GPU VA for a different allocation generation.
    assert(addressSpace.unmapBuffer(gpuVa));
    assert(addressSpace.unregisterMemory(77));
    assert(memory.unmapAllocation(77, oldAllocation.generation).ok);

    std::array<uint8_t, 0x1000> newBytes{};
    newBytes.fill(0xC9);
    const auto newAllocation =
        memory.mapAllocation(77, newBytes.data(), newBytes.size());
    assert(newAllocation.ok);
    assert(newAllocation.generation != oldAllocation.generation);
    assert(addressSpace.registerMemory(77, newBytes.size(),
                                       newAllocation.generation));
    assert(addressSpace.mapBufferAt(77, 0, newBytes.size(), gpuVa));

    TegraGpuBufferValidation validation(addressSpace, &memory);
    std::array<uint8_t, 16> readback{};
    readback.fill(0x5A);

    // A value-snapshot of the retired mapping must not gain authority over the
    // replacement allocation. Failure must also leave the caller buffer intact.
    assert(!validation.readResolvedMapping(oldResolution, readback.data(),
                                           readback.size()));
    assert(validation.error() == "guestGpuAllocationGenerationMismatch");
    for (const uint8_t byte : readback) assert(byte == 0x5A);

    TegraGpuAddressSpace::ResolvedMapping currentResolution{};
    assert(addressSpace.resolve(gpuVa + 0x20, readback.size(), currentResolution));
    assert(currentResolution.allocationGeneration == newAllocation.generation);
    assert(validation.readResolvedMapping(currentResolution, readback.data(),
                                          readback.size()));
    for (const uint8_t byte : readback) assert(byte == 0xC9);

    assert(addressSpace.unmapBuffer(gpuVa));
    assert(addressSpace.freeSpace(gpuVa, 1, 0x1000));
    assert(addressSpace.unregisterMemory(77));
    assert(memory.unmapAllocation(77, newAllocation.generation).ok);
    assert(addressSpace.mappingCount() == 0);
    assert(addressSpace.reservationCount() == 0);
    assert(memory.mappedBytes() == 0);
    return 0;
}
