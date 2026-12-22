#include "tegra_gpu_buffer_validation.h"
#include <limits>
#include <utility>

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
    clearError();
    if (byteSize == 0) { setError("emptyGpuBufferRange"); return false; }
    if (requiredAlignment == 0 || startGpuVa % requiredAlignment != 0) {
        setError("gpuBufferAddressMisaligned"); return false;
    }
    if (startGpuVa > std::numeric_limits<uint64_t>::max() - byteSize) {
        setError("gpuBufferRangeOverflow"); return false;
    }
    TegraGpuAddressSpace::ResolvedMapping mapping{};
    std::string sourceError;
    const bool resolved = externalResolver_ != nullptr
        ? externalResolver_(externalContext_, startGpuVa, byteSize, mapping, sourceError)
        : addressSpace_.resolve(startGpuVa, byteSize, mapping);
    if (!resolved || mapping.contiguousBytes < byteSize) {
        setError(sourceError.empty()
            ? "gpuBufferRangeUnmappedOrOutOfBounds" : sourceError);
        return false;
    }
    result.mapping = mapping;
    result.gpuVa = startGpuVa;
    result.sizeBytes = byteSize;
    return true;
}

bool TegraGpuBufferValidation::validateVertexRange(
    uint64_t startGpuVa, uint64_t inclusiveLimitGpuVa,
    uint64_t requiredAlignment, ValidatedRange& result) {
    clearError();
    if (inclusiveLimitGpuVa < startGpuVa) {
        setError("vertexLimitBeforeStart"); return false;
    }
    if (inclusiveLimitGpuVa == std::numeric_limits<uint64_t>::max()) {
        setError("gpuBufferRangeOverflow"); return false;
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
    clearError();
    if (wordCount == 0) { setError("emptyCommandList"); return false; }
    if (wordCount > std::numeric_limits<uint64_t>::max() / sizeof(uint32_t)) {
        setError("commandListSizeOverflow"); return false;
    }
    return validateSpan(startGpuVa, wordCount * sizeof(uint32_t), alignof(uint32_t), result);
}

bool TegraGpuBufferValidation::readResolvedMapping(
    const TegraGpuAddressSpace::ResolvedMapping& mapping,
    uint8_t* destination, size_t size, uint64_t* allocationGeneration,
    uint64_t* contentRevision) const {
    clearError();
    if (destination == nullptr || size == 0 ||
        static_cast<uint64_t>(size) > mapping.contiguousBytes) {
        setError("invalidResolvedMappingReadRequest"); return false;
    }
    if (externalReader_ != nullptr) {
        if (mapping.sourceGpuVa == 0 || mapping.allocationGeneration == 0) {
            setError("authenticatedTitleGpuMappingIdentityMissing");
            return false;
        }
        std::string sourceError;
        uint64_t revision = 0;
        if (!externalReader_(externalContext_, mapping, destination, size,
                             &revision, sourceError) || revision == 0) {
            setError(sourceError.empty()
                ? "authenticatedTitleGuestMemoryReadFailed" : sourceError);
            return false;
        }
        if (allocationGeneration != nullptr)
            *allocationGeneration = mapping.allocationGeneration;
        if (contentRevision != nullptr) *contentRevision = revision;
        return true;
    }
    if (memory_ == nullptr) { setError("guestGpuMemoryUnavailable"); return false; }
    if (mapping.allocationGeneration == 0) {
        setError("gpuMappingHasNoBackingGeneration");
        return false;
    }
    GuestGpuMemory::AllocationReadLease lease;
    std::string leaseError;
    if (!memory_->acquireAllocationReadLease(mapping.memoryHandle,
                                             mapping.allocationGeneration,
                                             lease, leaseError)) {
        setError(leaseError);
        return false;
    }
    const MemoryReport report = lease.read(mapping.bufferOffset, destination, size);
    if (!report.ok) { setError(report.error); return false; }
    if (allocationGeneration != nullptr) *allocationGeneration = report.generation;
    if (contentRevision != nullptr) *contentRevision = report.contentRevision;
    return true;
}

bool TegraGpuBufferValidation::readMapped(uint64_t gpuVa, uint8_t* destination,
                                          size_t size, uint64_t* allocationGeneration,
                                          uint64_t* contentRevision) const {
    clearError();
    if (destination == nullptr || size == 0) {
        setError("invalidMappedReadRequest"); return false;
    }
    TegraGpuAddressSpace::ResolvedMapping mapping{};
    std::string sourceError;
    const bool resolved = externalResolver_ != nullptr
        ? externalResolver_(externalContext_, gpuVa, static_cast<uint64_t>(size),
                            mapping, sourceError)
        : addressSpace_.resolve(gpuVa, static_cast<uint64_t>(size), mapping);
    if (!resolved || mapping.contiguousBytes < static_cast<uint64_t>(size)) {
        setError(sourceError.empty()
            ? "gpuBufferRangeUnmappedOrOutOfBounds" : sourceError);
        return false;
    }
    return readResolvedMapping(mapping, destination, size,
                               allocationGeneration, contentRevision);
}

bool TegraGpuBufferValidation::validateVertexFetch(
    uint64_t streamGpuVa, uint64_t firstVertex, uint64_t vertexCount,
    uint64_t strideBytes, uint64_t attributeOffset, uint64_t attributeWidth,
    ValidatedRange& result) {
    clearError();
    if (vertexCount == 0 || strideBytes == 0 || attributeWidth == 0) {
        setError("invalidVertexFetchGeometry"); return false;
    }
    if (attributeOffset > strideBytes || attributeWidth > strideBytes - attributeOffset) {
        setError("vertexAttributeExceedsStride"); return false;
    }
    uint64_t firstOffset = 0, attributeStartOffset = 0, fetchStart = 0;
    if (!checkedMultiply(firstVertex, strideBytes, firstOffset) ||
        !checkedAdd(firstOffset, attributeOffset, attributeStartOffset) ||
        !checkedAdd(streamGpuVa, attributeStartOffset, fetchStart)) {
        setError("vertexFetchAddressOverflow"); return false;
    }
    uint64_t precedingBytes = 0, fetchBytes = 0;
    if (!checkedMultiply(vertexCount - 1, strideBytes, precedingBytes) ||
        !checkedAdd(precedingBytes, attributeWidth, fetchBytes)) {
        setError("vertexFetchSizeOverflow"); return false;
    }
    return validateSpan(fetchStart, fetchBytes, 1, result);
}

void TegraGpuBufferValidation::clearError() const {
    std::lock_guard<std::mutex> lock(errorMutex_);
    error_.clear();
}

void TegraGpuBufferValidation::setError(std::string error) const {
    std::lock_guard<std::mutex> lock(errorMutex_);
    error_ = std::move(error);
}

std::string TegraGpuBufferValidation::error() const {
    std::lock_guard<std::mutex> lock(errorMutex_);
    return error_;
}

} // namespace peanuts::gpu
