#include "tegra_gpu_buffer_validation.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <atomic>
#include <thread>
using peanuts::gpu::TegraGpuAddressSpace;
using peanuts::gpu::TegraGpuBufferValidation;

int main() {
    TegraGpuAddressSpace as;
    assert(as.addVaRegion(0x10000000, 0x1000, 32));
    assert(as.registerMetadataMemory(11, 0x8000));
    uint64_t va = 0;
    assert(as.allocateSpace(8, 0x1000, 0x1000, va));
    assert(as.mapBufferAt(11, 0, 0x8000, va));

    TegraGpuBufferValidation validation(as);
    TegraGpuBufferValidation::ValidatedRange range{};
    assert(validation.validateVertexRange(va, va + 0xff, 4, range));
    assert(range.sizeBytes == 0x100);
    assert(range.mapping.memoryHandle == 11 && range.mapping.bufferOffset == 0);
    assert(!validation.validateVertexRange(va + 1, va + 0xff, 4, range));
    assert(validation.error() == "gpuBufferAddressMisaligned");
    assert(!validation.validateVertexRange(va + 0x100, va + 0xff, 4, range));
    assert(validation.error() == "vertexLimitBeforeStart");
    assert(!validation.validateVertexRange(va + 0x7fff, va + 0x8000, 1, range));
    assert(validation.error() == "gpuBufferRangeUnmappedOrOutOfBounds");

    assert(validation.validateIndexRange(va + 0x100, 0x200, 2, range));
    assert(range.mapping.bufferOffset == 0x100);
    assert(!validation.validateIndexRange(va + 0x101, 0x20, 2, range));

    // Three vertices: first=2, stride=16, attribute offset=4, width=8.
    assert(validation.validateVertexFetch(va, 2, 3, 16, 4, 8, range));
    assert(range.gpuVa == va + 36 && range.sizeBytes == 40);
    // A fetch whose exclusive end crosses the mapped allocation is rejected.
    assert(!validation.validateVertexFetch(va, 2048, 1, 16, 4, 8, range));
    assert(validation.error() == "gpuBufferRangeUnmappedOrOutOfBounds");
    assert(!validation.validateVertexFetch(va, UINT64_MAX, 2, 16, 0, 4, range));
    assert(validation.error() == "vertexFetchAddressOverflow");
    assert(!validation.validateVertexFetch(va, 0, 1, 16, 12, 8, range));
    assert(validation.error() == "vertexAttributeExceedsStride");

    assert(validation.validateCommandList(va + 0x1000, 16, range));
    assert(range.sizeBytes == 64);
    assert(!validation.validateCommandList(va + 0x1002, 4, range));
    assert(validation.error() == "gpuBufferAddressMisaligned");
    assert(!validation.validateCommandList(va, 0, range));
    assert(validation.error() == "emptyCommandList");
    assert(!validation.validateIndexRange(UINT64_MAX - 3, 8, 1, range));
    assert(validation.error() == "gpuBufferRangeOverflow");

    // Metadata-only mappings remain useful for range validation, but may
    // never wildcard-match a real backing allocation during a byte read.
    {
        peanuts::gpu::GuestGpuMemory backing;
        const uint8_t bytes[16] = {};
        const auto allocation = backing.mapAllocation(12, bytes, sizeof(bytes));
        assert(allocation.ok && allocation.generation != 0);
        TegraGpuAddressSpace metadataSpace;
        assert(metadataSpace.addVaRegion(0x30000000, 0x1000, 1));
        assert(metadataSpace.registerMetadataMemory(12, sizeof(bytes)));
        uint64_t metadataVa = 0;
        assert(metadataSpace.allocateSpace(1, 0x1000, 0x1000, metadataVa));
        assert(metadataSpace.mapBufferAt(12, 0, sizeof(bytes), metadataVa));
        TegraGpuBufferValidation metadataValidation(metadataSpace, &backing);
        uint8_t readback[4]{};
        assert(!metadataValidation.readMapped(metadataVa, readback, sizeof(readback)));
        assert(metadataValidation.error() == "gpuMappingHasNoBackingGeneration");
    }

    // A single validator can service concurrent calls without racing its
    // shared last-diagnostic slot. Each operation remains independently valid.
    {
        std::atomic<bool> start{false};
        std::atomic<bool> failed{false};
        std::thread misaligned([&] {
            while (!start.load(std::memory_order_acquire)) std::this_thread::yield();
            for (int i = 0; i < 2000; ++i) {
                TegraGpuBufferValidation::ValidatedRange localRange{};
                if (validation.validateIndexRange(va + 1, 16, 4, localRange)) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
            }
        });
        std::thread invalidSize([&] {
            while (!start.load(std::memory_order_acquire)) std::this_thread::yield();
            for (int i = 0; i < 2000; ++i) {
                TegraGpuBufferValidation::ValidatedRange localRange{};
                if (validation.validateIndexRange(va, 0, 1, localRange)) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
            }
        });
        start.store(true, std::memory_order_release);
        misaligned.join();
        invalidSize.join();
        assert(!failed.load());
        const std::string finalDiagnostic = validation.error();
        assert(finalDiagnostic.empty() ||
               finalDiagnostic == "gpuBufferAddressMisaligned" ||
               finalDiagnostic == "emptyGpuBufferRange");
    }

    std::cout << "Tegra GPU buffer validation tests: PASS\n";
}
