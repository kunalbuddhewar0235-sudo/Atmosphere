#include "tegra_gpu_buffer_validation.h"
#include <limits>

namespace peanuts::gpu {
namespace {
bool checkedAdd(uint64_t a, uint64_t b, uint64_t& out) {
    if (a > std::numeric_limits<uint64_t>::max() - b) return false;
    out = a + b;
    return true;
}
bool checkedMultiply(uint64_t a, uint64_t b, uint64_t& out) {
    if (b != 0 && a > std::numeric_limits<uint64_t>::max() / b) return false;
    out = a * b;
    return true;
}
}

bool TegraGpuBufferValidation::validateSpan(uint64_t startGpuVa, uint64_t byteSize,
                                             uint64_t requiredAlignment,
                                             ValidatedRange& result) {
    error_.clear();
    if (byteSize == 0) { error_ = "emptyGpuBufferRange"; return false; }
    if (requiredAlignment == 0 || startGpuVa % requiredAlignment != 0) {
        error_ = "gpuBufferAddressMisaligned"; return false;
    }
    if (startGpuVa > std::numeric_limits<uint64_t>::max() - byteSize) {
        error_ = "gpuBufferRangeOverflow"; return false;
    }
    TegraGpuAddressSpace::ResolvedMapping mapping{};
    if (!addressSpace_.resolve(startGpuVa, byteSize, mapping)) {
        error_ = "gpuBufferRangeUnmappedOrOutOfBounds"; return false;
    }
    result.mapping = mapping;
    result.gpuVa = startGpuVa;
    result.sizeBytes = byteSize;
    return true;
}

bool TegraGpuBufferValidation::validateVertexRange(
    uint64_t startGpuVa, uint64_t inclusiveLimitGpuVa,
    uint64_t requiredAlignment, ValidatedRange& result) {
    error_.clear();
    if (inclusiveLimitGpuVa < startGpuVa) {
        error_ = "vertexLimitBeforeStart"; return false;
    }
    if (inclusiveLimitGpuVa == std::numeric_limits<uint64_t>::max()) {
        error_ = "gpuBufferRangeOverflow"; return false;
    }
    return validateSpan(startGpuVa, inclusiveLimitGpuVa - startGpuVa + 1,
                        requiredAlignment, result);
}

bool TegraGpuBufferValidation::validateIndexRange(
    uint64_t startGpuVa, uint64_t byteSize, uint64_t requiredAlignment,
    ValidatedRange& result) {
    return validateSpan(startGpuVa, byteSize, requiredAlignment, result);
}

bool TegraGpuBufferValidation::validateCommandList(
    uint64_t startGpuVa, uint64_t wordCount, ValidatedRange& result) {
    error_.clear();
    if (wordCount == 0) { error_ = "emptyCommandList"; return false; }
    if (wordCount > std::numeric_limits<uint64_t>::max() / sizeof(uint32_t)) {
        error_ = "commandListSizeOverflow"; return false;
    }
    return validateSpan(startGpuVa, wordCount * sizeof(uint32_t), alignof(uint32_t), result);
}

bool TegraGpuBufferValidation::readResolvedMapping(
    const TegraGpuAddressSpace::ResolvedMapping& mapping,
    uint8_t* destination, size_t size, uint64_t* allocationGeneration,
    uint64_t* contentRevision) const {
    error_.clear();
    if (memory_ == nullptr) { error_ = "guestGpuMemoryUnavailable"; return false; }
    if (destination == nullptr || size == 0 ||
        static_cast<uint64_t>(size) > mapping.contiguousBytes) {
        error_ = "invalidResolvedMappingReadRequest"; return false;
    }
    GuestGpuMemory::AllocationReadLease lease;
    if (!memory_->acquireAllocationReadLease(mapping.memoryHandle,
                                             mapping.allocationGeneration,
                                             lease, error_)) return false;
    const MemoryReport report = lease.read(mapping.bufferOffset, destination, size);
    if (!report.ok) { error_ = report.error; return false; }
    if (allocationGeneration != nullptr) *allocationGeneration = report.generation;
    if (contentRevision != nullptr) *contentRevision = report.contentRevision;
    return true;
}

bool TegraGpuBufferValidation::readMapped(uint64_t gpuVa, uint8_t* destination,
                                          size_t size, uint64_t* allocationGeneration,
                                          uint64_t* contentRevision) const {
    error_.clear();
    if (destination == nullptr || size == 0) {
        error_ = "invalidMappedReadRequest"; return false;
    }
    TegraGpuAddressSpace::ResolvedMapping mapping{};
    if (!addressSpace_.resolve(gpuVa, static_cast<uint64_t>(size), mapping)) {
        error_ = "gpuBufferRangeUnmappedOrOutOfBounds"; return false;
    }
    return readResolvedMapping(mapping, destination, size,
                               allocationGeneration, contentRevision);
}

bool TegraGpuBufferValidation::validateVertexFetch(
    uint64_t streamGpuVa, uint64_t firstVertex, uint64_t vertexCount,
    uint64_t strideBytes, uint64_t attributeOffset, uint64_t attributeWidth,
    ValidatedRange& result) {
    error_.clear();
    if (vertexCount == 0 || strideBytes == 0 || attributeWidth == 0) {
        error_ = "invalidVertexFetchGeometry"; return false;
    }
    if (attributeOffset > strideBytes || attributeWidth > strideBytes - attributeOffset) {
        error_ = "vertexAttributeExceedsStride"; return false;
    }
    uint64_t firstOffset = 0, attributeStartOffset = 0, fetchStart = 0;
    if (!checkedMultiply(firstVertex, strideBytes, firstOffset) ||
        !checkedAdd(firstOffset, attributeOffset, attributeStartOffset) ||
        !checkedAdd(streamGpuVa, attributeStartOffset, fetchStart)) {
        error_ = "vertexFetchAddressOverflow"; return false;
    }
    uint64_t precedingBytes = 0, fetchBytes = 0;
    if (!checkedMultiply(vertexCount - 1, strideBytes, precedingBytes) ||
        !checkedAdd(precedingBytes, attributeWidth, fetchBytes)) {
        error_ = "vertexFetchSizeOverflow"; return false;
    }
    return validateSpan(fetchStart, fetchBytes, 1, result);
}

} // namespace peanuts::gpu
