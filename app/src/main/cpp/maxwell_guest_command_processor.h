#pragma once
#include "maxwell_command_stream.h"
#include "maxwell_vulkan_draw_description.h"
#include "maxwell_b_state.h"
#include "maxwell_render_state_capture.h"
#include "tegra_gpu_buffer_validation.h"
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::maxwell {

// Output for one draw decoded from a mapped guest pushbuffer. A descriptor
// marked not-ready is deliberately returned as a rejection, never submitted.
struct GuestDrawCandidate {
    uint8_t subchannel = 0;
    VulkanPipelineStateDescription description{};
};

struct GuestCommandProcessReport {
    bool ok = false;
    bool commandStateUpdated = false;
    bool drawValidationComplete = false;
    size_t commandPackets = 0;
    size_t methodWrites = 0;
    size_t recognizedMethods = 0;
    size_t unhandledMethods = 0;
    size_t unsupportedMethodWrites = 0;
    size_t drawCommands = 0;
    size_t readyDraws = 0;
    size_t rejectedDraws = 0;
    size_t renderStateWrites = 0;
    std::string error;
    std::vector<GuestDrawCandidate> draws;
};

// Stateful ingestion for the currently supported, mapped-allocation subset of
// Maxwell B197 pushbuffers. The caller owns memory/address-space lifetime and
// must serialize calls. This class does not implement Tegra hardware GMMU,
// pushbuffer chaining, semaphore scheduling, shader translation, or submission.
class MaxwellGuestCommandProcessor {
public:
    explicit MaxwellGuestCommandProcessor(
        peanuts::gpu::TegraGpuBufferValidation& buffers)
        : buffers_(buffers) {}

    GuestCommandProcessReport process(uint64_t guestGpuVa, size_t wordCount,
                                      size_t maxWords = 1048576u,
                                      size_t maxWrites = 65536u);

    const MaxwellBState& state() const { return state_; }
    const MaxwellRenderStateCapture& renderState() const { return renderState_; }
    void reset() { state_.clear(); renderState_.clear(); }

private:
    peanuts::gpu::TegraGpuBufferValidation& buffers_;
    MaxwellBState state_{};
    MaxwellRenderStateCapture renderState_{};
};

} // namespace peanuts::maxwell
