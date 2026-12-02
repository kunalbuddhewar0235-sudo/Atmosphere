#pragma once
#include "tegra_gpu_address_space.h"
#include <cstdint>
#include <string>

namespace peanuts::gpu {

// Validates guest-supplied GPU buffer spans against the Phase 0.15 VA map.
// This is bounds validation only: it does not decode GPU commands or submit work.
class TegraGpuBufferValidation {
public:
    struct ValidatedRange {
        TegraGpuAddressSpace::ResolvedMapping mapping{};
        uint64_t gpuVa = 0;
        uint64_t sizeBytes = 0;
    };

    explicit TegraGpuBufferValidation(const TegraGpuAddressSpace& addressSpace)
        : addressSpace_(addressSpace) {}

    // Vertex array START/LIMIT are documented as GPU VAs; LIMIT is inclusive.
    bool validateVertexRange(uint64_t startGpuVa, uint64_t inclusiveLimitGpuVa,
                             uint64_t requiredAlignment, ValidatedRange& result);

    // The caller supplies the byte span after decoding the guest's index count/type.
    // Index element encodings are deliberately not inferred in this layer.
    bool validateIndexRange(uint64_t startGpuVa, uint64_t byteSize,
                            uint64_t requiredAlignment, ValidatedRange& result);

    // Switch push-buffer entries point to command lists made of 32-bit words.
    bool validateCommandList(uint64_t startGpuVa, uint64_t wordCount,
                             ValidatedRange& result);

    const std::string& error() const { return error_; }

private:
    bool validateSpan(uint64_t startGpuVa, uint64_t byteSize,
                      uint64_t requiredAlignment, ValidatedRange& result);
    const TegraGpuAddressSpace& addressSpace_;
    std::string error_;
};

} // namespace peanuts::gpu
