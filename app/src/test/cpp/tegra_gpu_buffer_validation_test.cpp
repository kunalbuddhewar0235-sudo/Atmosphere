#include "tegra_gpu_buffer_validation.h"
#include <cassert>
#include <cstdint>
#include <iostream>
using peanuts::gpu::TegraGpuAddressSpace;
using peanuts::gpu::TegraGpuBufferValidation;

int main() {
    TegraGpuAddressSpace as;
    assert(as.addVaRegion(0x10000000, 0x1000, 32));
    assert(as.registerMemory(11, 0x8000));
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
    // Last attribute byte exactly at the end of the mapped allocation.
    assert(validation.validateVertexFetch(va, 2045, 1, 16, 4, 8, range) == false);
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

    std::cout << "Tegra GPU buffer validation tests: PASS\n";
}
