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
    assert(oldResolution.allocationGeneration == oldAllocation.generation);

    // Retire the mapping and backing allocation, then reuse the same numeric
    // handle and GPU VA with a new allocation generation.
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
    std::string error;

    // A previously resolved VA mapping must not be rebound to the replacement
    // allocation merely because the numeric handle and address were reused.
    assert(!validation.readResolvedMapping(oldResolution, readback.data(),
                                           readback.size()));
    error = validation.error();
    assert(error == "guestGpuAllocationGenerationMismatch");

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
    return 0;
}
