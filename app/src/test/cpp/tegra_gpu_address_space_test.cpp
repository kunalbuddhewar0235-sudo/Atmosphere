#include "tegra_gpu_address_space.h"
#include <cassert>
#include <cstdint>
#include <iostream>
using peanuts::gpu::TegraGpuAddressSpace;
int main() {
    TegraGpuAddressSpace as;
    assert(as.addVaRegion(0x10000000, 0x10000, 64));
    assert(!as.addVaRegion(0x10010000, 0x10000, 4)); // overlaps previous region
    assert(as.registerMemory(7, 0x40000));
    uint64_t va = 0;
    assert(as.allocateSpace(4, 0x10000, 0x10000, va));
    assert(va == 0x10000000);
    assert(!as.allocateSpace(1, 0x20000, 0x20000, va)); // page size not reported for this VA region
    assert(as.mapBufferAt(7, 0x2000, 0x8000, 0x10000000));
    TegraGpuAddressSpace::ResolvedMapping resolved;
    assert(as.resolve(0x10001000, 0x100, resolved));
    assert(resolved.memoryHandle == 7 && resolved.bufferOffset == 0x3000);
    assert(resolved.contiguousBytes == 0x7000);
    assert(!as.mapBufferAt(7, 0x2000, 0x8000, 0x10001000));
    assert(as.error() == "gpuVaMappingOverlap");
    assert(!as.unregisterMemory(7));
    assert(as.error() == "memoryObjectStillMapped");
    assert(!as.freeSpace(0x10000000, 4, 0x10000));
    assert(as.error() == "reservationStillMapped");
    assert(as.unmapBuffer(0x10000000));
    assert(as.freeSpace(0x10000000, 4, 0x10000));
    assert(as.unregisterMemory(7));
    assert(!as.resolve(0x10000000, 4, resolved));
    std::cout << "Tegra GPU address-space metadata tests: PASS\n";
}
