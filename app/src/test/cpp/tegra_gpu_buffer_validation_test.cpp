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

    // Inclusive vertex LIMIT: 0x100000ff means 256 bytes.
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

    // Command lists are supplied as a count of documented 32-bit words.
    assert(validation.validateCommandList(va + 0x1000, 16, range));
    assert(range.sizeBytes == 64);
    assert(!validation.validateCommandList(va + 0x1002, 4, range));
    assert(validation.error() == "gpuBufferAddressMisaligned");
    assert(!validation.validateCommandList(va, 0, range));
    assert(validation.error() == "emptyCommandList");

    assert(!validation.validateIndexRange(UINT64_MAX - 3, 8, 1, range));
    assert(validation.error() == "gpuBufferRangeOverflow");

    std::cout << "Tegra GPU buffer validation tests: PASS\\n";
}
