#include "tegra_gpu_address_space.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <atomic>
#include <thread>
using peanuts::gpu::TegraGpuAddressSpace;
int main() {
    TegraGpuAddressSpace as;
    assert(as.addVaRegion(0x10000000, 0x10000, 64));
    assert(!as.addVaRegion(0x10010000, 0x10000, 4)); // overlaps previous region
    assert(as.registerMemory(7, 0x40000, 101));
    uint64_t va = 0;
    assert(as.allocateSpace(4, 0x10000, 0x10000, va));
    assert(va == 0x10000000);
    assert(!as.allocateSpace(1, 0x20000, 0x20000, va)); // page size not reported for this VA region
    assert(as.mapBufferAt(7, 0x2000, 0x8000, 0x10000000));
    TegraGpuAddressSpace::ResolvedMapping resolved;
    assert(as.resolve(0x10001000, 0x100, resolved));
    assert(resolved.memoryHandle == 7 && resolved.bufferOffset == 0x3000);
    assert(resolved.contiguousBytes == 0x7000);
    assert(resolved.allocationGeneration == 101);
    assert(!as.mapBufferAt(7, 0x2000, 0x8000, 0x10001000));
    assert(as.error() == "gpuVaMappingOverlap");
    assert(!as.unregisterMemory(7));
    assert(as.error() == "memoryObjectStillMapped");
    assert(!as.freeSpace(0x10000000, 4, 0x10000));
    assert(as.error() == "reservationStillMapped");
    assert(as.unmapBuffer(0x10000000));
    assert(as.freeSpace(0x10000000, 4, 0x10000));
    assert(as.unregisterMemory(7));
    resolved.memoryHandle = 0xDEAD;
    resolved.bufferOffset = 0xBAD;
    resolved.contiguousBytes = 0x1234;
    resolved.allocationGeneration = 0x5678;
    assert(!as.resolve(0x10000000, 4, resolved));
    assert(resolved.memoryHandle == 0 && resolved.bufferOffset == 0 &&
           resolved.contiguousBytes == 0 && resolved.allocationGeneration == 0);

    // Boundary and overflow cases for the metadata-level VA/mapping model.
    TegraGpuAddressSpace bounded;
    assert(bounded.addVaRegion(0x20000000, 0x1000, 8));
    assert(!bounded.addVaRegion(UINT64_MAX - 0xFFF, 0x1000, 2));
    assert(bounded.error() == "vaRegionOverflow");
    assert(!bounded.registerMemory(10, 0x1000, 0));
    assert(bounded.error() == "backedMemoryGenerationRequired");
    assert(bounded.registerMetadataMemory(8, 0x4000));
    uint64_t boundedVa = 0;
    assert(bounded.allocateSpace(4, 0x1000, 0x1000, boundedVa));
    assert(boundedVa == 0x20000000);

    // A failed allocation must clear a reused output variable rather than
    // leaking the previous successful GPU VA to the caller.
    {
        TegraGpuAddressSpace outputContract;
        assert(outputContract.addVaRegion(0x40000000, 0x1000, 2));
        uint64_t outputVa = 0xDEADBEEF;
        assert(!outputContract.allocateSpace(3, 0x1000, 0x1000, outputVa));
        assert(outputVa == 0);
        assert(outputContract.error() == "noVaRegionSpaceAvailable");
        outputVa = 0xCAFEBABE;
        assert(!outputContract.allocateSpace(0, 0x1000, 0x1000, outputVa));
        assert(outputVa == 0);
        assert(outputContract.error() == "invalidAllocationGeometry");
    }

    // Backing-object bounds must be rejected before a mapping is recorded.
    assert(!bounded.mapBufferAt(8, 0x3000, 0x2000, boundedVa));
    assert(bounded.error() == "invalidBufferMappingRange");
    assert(bounded.mappingCount() == 0);

    // A GPU VA just beyond the reservation is not a valid mapping target.
    assert(!bounded.mapBufferAt(8, 0, 0x1000, boundedVa + 0x4000));
    assert(bounded.error() == "gpuVaNotReserved");
    assert(!bounded.mapBufferAt(8, 0, UINT64_MAX, boundedVa));
    assert(bounded.error() == "invalidBufferMappingRange");
    assert(bounded.mappingCount() == 0);

    assert(bounded.mapBufferAt(8, 0, 0x4000, boundedVa));
    assert(bounded.mappingCount() == 1);
    assert(bounded.resolve(boundedVa + 0x3FFF, 1, resolved));
    assert(resolved.memoryHandle == 8 && resolved.bufferOffset == 0x3FFF);
    assert(resolved.contiguousBytes == 1);
    assert(!bounded.resolve(boundedVa + 0x3FFF, 2, resolved));
    assert(!bounded.resolve(boundedVa, 0, resolved));
    assert(!bounded.freeSpace(boundedVa, 4, 0x1000));
    assert(bounded.error() == "reservationStillMapped");
    assert(bounded.unmapBuffer(boundedVa));
    assert(bounded.freeSpace(boundedVa, 4, 0x1000));
    assert(bounded.unregisterMemory(8));
    assert(bounded.mappingCount() == 0 && bounded.reservationCount() == 0);

    // Concurrent resolve and mapping replacement are serialized by the
    // address-space lock. A reader observes either a complete old/new mapping
    // or an unmapped interval, never partially mutated metadata.
    {
        TegraGpuAddressSpace concurrent;
        assert(concurrent.addVaRegion(0x30000000, 0x1000, 4));
        assert(concurrent.registerMemory(9, 0x4000, 9));
        uint64_t concurrentVa = 0;
        assert(concurrent.allocateSpace(4, 0x1000, 0x1000, concurrentVa));
        assert(concurrent.mapBufferAt(9, 0, 0x4000, concurrentVa));
        std::atomic<bool> start{false};
        std::atomic<uint32_t> successfulResolves{0};
        std::thread reader([&] {
            while (!start.load()) {}
            for (size_t i = 0; i < 5000; ++i) {
                TegraGpuAddressSpace::ResolvedMapping current{};
                if (concurrent.resolve(concurrentVa, 16, current)) {
                    assert(current.memoryHandle == 9);
                    assert(current.allocationGeneration == 9);
                    ++successfulResolves;
                }
            }
        });
        std::thread writer([&] {
            start.store(true);
            for (size_t i = 0; i < 1000; ++i) {
                assert(concurrent.unmapBuffer(concurrentVa));
                assert(concurrent.mapBufferAt(9, 0, 0x4000, concurrentVa));
            }
        });
        reader.join();
        writer.join();
        assert(successfulResolves.load() > 0);
        assert(concurrent.mappingCount() == 1);
    }

    std::cout << "Tegra GPU address-space metadata tests: PASS\n";
}
