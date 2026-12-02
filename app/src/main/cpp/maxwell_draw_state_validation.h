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
    bool indexBufferMapped = false;
    bool allReferencedAddressesMapped = false;
    size_t activeAttributes = 0;
    size_t validatedVertexStreams = 0;
    uint64_t indexBufferBytes = 0;
    std::string status;
};

// Builds a conservative diagnostic snapshot from decoded Maxwell B state.
// It validates mapped starting points / declared index-buffer extent only;
// it does not infer attribute element widths, vertex fetch extents or GPU execution.
class MaxwellDrawStateValidator {
public:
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
