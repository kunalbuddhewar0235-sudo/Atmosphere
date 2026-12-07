#pragma once
#include "tegra_gpu_address_space.h"
#include "guest_gpu_memory.h"
#include <cstddef>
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

    explicit TegraGpuBufferValidation(const TegraGpuAddressSpace& addressSpace,
                                      const GuestGpuMemory* memory = nullptr)
        : addressSpace_(addressSpace), memory_(memory) {}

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

    // Resolves a GPU VA and copies bytes while holding the allocation read lock.
    // Generation identifies the allocation lifetime; contentRevision changes
    // after each successful handle-backed write.
    bool readMapped(uint64_t gpuVa, uint8_t* destination, size_t size,
                    uint64_t* allocationGeneration = nullptr,
                    uint64_t* contentRevision = nullptr) const;

    const std::string& error() const { return error_; }

private:
    bool validateSpan(uint64_t startGpuVa, uint64_t byteSize,
                      uint64_t requiredAlignment, ValidatedRange& result);
    const TegraGpuAddressSpace& addressSpace_;
    const GuestGpuMemory* memory_ = nullptr;
    mutable std::string error_;
};

} // namespace peanuts::gpu
