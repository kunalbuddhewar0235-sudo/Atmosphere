#include "maxwell_guest_command_processor.h"
#include <array>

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

    // MaxwellBState::apply is transactional: malformed method streams leave
    // the previously accepted register state untouched.
    const MaxwellBReport applied = state_.apply(decoded);
    if (!applied.ok) {
        report.error = applied.error.empty() ? "maxwellBStateApplyFailed" : applied.error;
        return report;
    }

    report.commandStateUpdated = true;
    report.commandPackets = decoded.packets;
    report.methodWrites = applied.writes;
    report.recognizedMethods = applied.recognized;
    report.unhandledMethods = applied.unhandled;
    report.drawCommands = state_.drawCount();

    std::array<bool, 8> visited{};
    for (size_t i = 0; i < state_.drawCount(); ++i) {
        const uint8_t subchannel = state_.drawCommands()[i].subchannel;
        if (subchannel >= visited.size()) {
            report.error = "drawSubchannelOutOfRange";
            state_.clearDrawCommands();
            return report;
        }
        if (visited[subchannel]) continue;
        visited[subchannel] = true;

        MaxwellVulkanDrawDescriptionBuilder builder(state_, buffers_);
        std::vector<VulkanPipelineStateDescription> descriptions;
        if (!builder.build(subchannel, descriptions)) {
            report.error = builder.error().empty()
                ? "maxwellDrawDescriptionBuildFailed" : builder.error();
            state_.clearDrawCommands();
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
    // This prevents re-submitting old draws when the next guest pushbuffer is
    // ingested while retaining the state required by subsequent method writes.
    state_.clearDrawCommands();
    report.drawValidationComplete = true;
    report.ok = true;
    return report;
}

} // namespace peanuts::maxwell
