#pragma once
#include "tegra_gpu_address_space.h"
#include <cstdint>
#include <string>

namespace peanuts::gpu {

class TegraGpuBufferValidation {
public:
    struct ValidatedRange {
        TegraGpuAddressSpace::ResolvedMapping mapping{};
        uint64_t gpuVa = 0;
        uint64_t sizeBytes = 0;
    };

    explicit TegraGpuBufferValidation(const TegraGpuAddressSpace& addressSpace)
        : addressSpace_(addressSpace) {}

    bool validateVertexRange(uint64_t startGpuVa, uint64_t inclusiveLimitGpuVa,
                             uint64_t requiredAlignment, ValidatedRange& result);
    bool validateIndexRange(uint64_t startGpuVa, uint64_t byteSize,
                            uint64_t requiredAlignment, ValidatedRange& result);
    bool validateCommandList(uint64_t startGpuVa, uint64_t wordCount,
                             ValidatedRange& result);

    // Validates every per-vertex attribute fetch for a non-indexed draw.
    // The computed range includes firstVertex, stride, attribute offset,
    // attribute width and the final vertex. It does not read guest memory.
    bool validateVertexFetch(uint64_t streamGpuVa, uint64_t firstVertex,
                             uint64_t vertexCount, uint64_t strideBytes,
                             uint64_t attributeOffset, uint64_t attributeWidth,
                             ValidatedRange& result);

    const std::string& error() const { return error_; }

private:
    bool validateSpan(uint64_t startGpuVa, uint64_t byteSize,
                      uint64_t requiredAlignment, ValidatedRange& result);
    const TegraGpuAddressSpace& addressSpace_;
    std::string error_;
};

} // namespace peanuts::gpu
