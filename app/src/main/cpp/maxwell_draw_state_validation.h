#pragma once
#include "maxwell_b_state.h"
#include "tegra_gpu_buffer_validation.h"
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::maxwell {

struct DrawStateDiagnostic {
    DrawCommand draw{};
    bool vertexBindingsComplete = false;
    bool vertexFetchRangesValidated = false;
    bool indexBufferMapped = false;
    bool indexValuesReadable = false;
    bool indexReadLimitExceeded = false;
    uint32_t minimumReferencedVertex = 0;
    uint32_t maximumReferencedVertex = 0;
    bool allReferencedAddressesMapped = false;
    size_t activeAttributes = 0;
    size_t validatedVertexStreams = 0;
    uint64_t indexBufferBytes = 0;
    std::string status;
};

// Validates vertex fetch spans for non-indexed draws and, when guest index
// allocation bytes are available, for indexed draws as well.
class MaxwellDrawStateValidator {
public:
    // Bound host memory used to snapshot guest index values during draw validation.
    // This is a diagnostic safety ceiling, not a Maxwell hardware limit.
    static constexpr size_t kMaximumIndexReadBytes = 4u * 1024u * 1024u;
    MaxwellDrawStateValidator(const MaxwellBState& state,
                              peanuts::gpu::TegraGpuBufferValidation& buffers)
        : state_(state), buffers_(buffers) {}

    bool build(uint8_t subchannel, std::vector<DrawStateDiagnostic>& output);
    const std::string& error() const { return error_; }

private:
    const MaxwellBState& state_;
    peanuts::gpu::TegraGpuBufferValidation& buffers_;
    std::string error_;
};

} // namespace peanuts::maxwell
