#include "tegra_gpu_buffer_validation.h"
#include <limits>

namespace peanuts::gpu {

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
    // Switchbrew documents push-buffer command/argument streams as 32-bit words.
    return validateSpan(startGpuVa, wordCount * sizeof(uint32_t), alignof(uint32_t), result);
}

} // namespace peanuts::gpu
