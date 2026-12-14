#include "tegra_gpu_address_space.h"

#include <cassert>
#include <cstdint>

using peanuts::gpu::TegraGpuAddressSpace;

int main() {
    TegraGpuAddressSpace addressSpace;
    assert(addressSpace.addVaRegion(0x50000000, 0x1000, 16));
    assert(addressSpace.registerMemory(17, 0x4000, 101));

    uint64_t gpuVa = 0;
    assert(addressSpace.allocateSpace(4, 0x1000, 0x1000, gpuVa));
    assert(addressSpace.mapBufferAt(17, 0, 0x4000, gpuVa));

    TegraGpuAddressSpace::ResolvedMapping first{};
    assert(addressSpace.resolve(gpuVa + 0x100, 0x100, first));
    assert(first.memoryHandle == 17);
    assert(first.allocationGeneration == 101);
    assert(first.bufferOffset == 0x100);

    // A mapping must be removed before the backing allocation can be
    // unregistered. Reusing the numeric handle must publish a new generation.
    assert(!addressSpace.unregisterMemory(17));
    assert(addressSpace.error() == "memoryObjectStillMapped");
    assert(addressSpace.unmapBuffer(gpuVa));
    assert(addressSpace.freeSpace(gpuVa, 4, 0x1000));
    assert(addressSpace.unregisterMemory(17));
    assert(!addressSpace.resolve(gpuVa, 4, first));

    assert(addressSpace.registerMemory(17, 0x2000, 202));
    uint64_t reusedVa = 0;
    assert(addressSpace.allocateSpace(2, 0x1000, 0x1000, reusedVa));
    assert(reusedVa == gpuVa);
    assert(addressSpace.mapBufferAt(17, 0, 0x2000, reusedVa));

    TegraGpuAddressSpace::ResolvedMapping second{};
    assert(addressSpace.resolve(reusedVa + 0x1FF0, 0x10, second));
    assert(second.memoryHandle == 17);
    assert(second.allocationGeneration == 202);
    assert(second.bufferOffset == 0x1FF0);
    assert(!addressSpace.resolve(reusedVa + 0x1FF0, 0x11, second));

    assert(addressSpace.unmapBuffer(reusedVa));
    assert(addressSpace.freeSpace(reusedVa, 2, 0x1000));
    assert(addressSpace.unregisterMemory(17));
    assert(addressSpace.mappingCount() == 0);
    assert(addressSpace.reservationCount() == 0);
    return 0;
}
