#include "maxwell_guest_command_processor.h"
#include <array>
#include <utility>

namespace peanuts::maxwell {

GuestCommandProcessReport MaxwellGuestCommandProcessor::process(
    uint64_t guestGpuVa, size_t wordCount, size_t maxWords, size_t maxWrites) {
    GuestCommandProcessReport report{};

    DecodeResult decoded{};
    std::string decodeError;
    if (!decodeMappedPushbuffer(buffers_, guestGpuVa, wordCount,
                                decoded, decodeError, maxWords, maxWrites)) {
        report.error = decodeError.empty() ? "mappedPushbufferDecodeFailed" : decodeError;
        return report;
    }

    // Keep the complete processor state transactional: decoding, method
    // application and draw-description validation all operate on a candidate.
    // A failed draw build must not leave register state advanced past a batch
    // that the caller was told had failed.
    MaxwellBState candidateState = state_;
    const MaxwellBReport applied = candidateState.apply(decoded);
    if (!applied.ok) {
        report.error = applied.error.empty() ? "maxwellBStateApplyFailed" : applied.error;
        return report;
    }

    // Raw render-state capture is a parallel, read-only consumer of the same
    // decoded method stream. It recognizes only NVIDIA-header-backed B197
    // method locations and preserves their values without translating them.
    MaxwellRenderStateCapture candidateRenderState = renderState_;
    const auto renderApplied = candidateRenderState.apply(decoded);
    if (!renderApplied.ok) {
        report.error = renderApplied.error.empty()
            ? "maxwellRenderStateCaptureFailed" : renderApplied.error;
        return report;
    }
    if (renderApplied.recognizedRenderWrites > applied.unhandled) {
        report.error = "renderStateMethodAccountingMismatch";
        return report;
    }
    const size_t unsupportedWrites =
        applied.unhandled - renderApplied.recognizedRenderWrites;
    report.unhandledMethods = unsupportedWrites;
    report.unsupportedMethodWrites = unsupportedWrites;
    if (unsupportedWrites != 0) {
        report.error = "unsupportedMaxwellMethodWrite";
        return report;
    }

    report.commandPackets = decoded.packets;
    report.methodWrites = applied.writes;
    report.renderStateWrites = renderApplied.recognizedRenderWrites;
    report.recognizedMethods = applied.recognized +
                               renderApplied.recognizedRenderWrites;
    report.drawCommands = candidateState.drawCount();

    std::array<bool, 8> visited{};
    for (size_t i = 0; i < candidateState.drawCount(); ++i) {
        const uint8_t subchannel = candidateState.drawCommands()[i].subchannel;
        if (subchannel >= visited.size()) {
            report.error = "drawSubchannelOutOfRange";
            return report;
        }
        if (visited[subchannel]) continue;
        visited[subchannel] = true;

        MaxwellVulkanDrawDescriptionBuilder builder(candidateState, buffers_);
        std::vector<VulkanPipelineStateDescription> descriptions;
        if (!builder.build(subchannel, descriptions)) {
            report.error = builder.error().empty()
                ? "maxwellDrawDescriptionBuildFailed" : builder.error();
            return report;
        }
        for (auto& description : descriptions) {
            GuestDrawCandidate candidate{};
            candidate.subchannel = subchannel;
            candidate.description = std::move(description);
            if (candidate.description.readyForVulkanPipeline) {
                ++report.readyDraws;
            } else {
                ++report.rejectedDraws;
            }
            report.draws.push_back(std::move(candidate));
        }
    }

    // Draw events are one-shot; register/object state persists across calls.
    // Commit only after every draw description has been built successfully.
    candidateState.clearDrawCommands();
    state_ = candidateState;
    renderState_ = candidateRenderState;
    report.commandStateUpdated = true;
    report.drawValidationComplete = true;
    report.ok = true;
    return report;
}

} // namespace peanuts::maxwell
