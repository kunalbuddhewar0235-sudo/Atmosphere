#include "maxwell_draw_state_validation.h"
#include "maxwell_vulkan_draw_description.h"
#include <limits>

namespace peanuts::maxwell {

bool MaxwellDrawStateValidator::build(uint8_t subchannel,
                                      std::vector<DrawStateDiagnostic>& output) {
    error_.clear();
    if (subchannel >= 8) { error_ = "invalidSubchannel"; return false; }
    std::vector<DrawStateDiagnostic> candidate;
    const auto& ib = state_.indexBuffer(subchannel);

    for (size_t drawIndex = 0; drawIndex < state_.drawCount(); ++drawIndex) {
        const auto& draw = state_.drawCommands()[drawIndex];
        if (draw.subchannel != subchannel) continue;

        DrawStateDiagnostic item{};
        item.draw = draw;
        bool vertexOk = true;
        bool addressOk = true;
        bool indexOk = true;
        bool fetchOk = !draw.indexed;

        for (uint8_t bank = 0; bank < 2; ++bank) {
            for (uint8_t attribute = 0; attribute < 16; ++attribute) {
                const auto& attr = state_.vertexAttribute(subchannel, bank != 0, attribute);
                if (!attr.valid || !attr.active) continue;
                ++item.activeAttributes;
                if (attr.stream >= 16) { vertexOk = false; continue; }
                const auto& stream = state_.vertexStream(subchannel, bank != 0, attr.stream);
                const uint8_t width = MaxwellVulkanDrawDescriptionBuilder::componentByteWidth(
                    attr.componentFormat);
                if (!stream.formatValid || !stream.enabled || !stream.addressValid ||
                    stream.stride == 0 || width == 0 || attr.numericType < 1 ||
                    attr.numericType > 7 ||
                    static_cast<uint32_t>(attr.offset) + width > stream.stride) {
                    vertexOk = false;
                    continue;
                }
                if (draw.indexed) {
                    // Index contents are not yet available through the VA model.
                    // A mapped stream base cannot prove the maximum referenced vertex.
                    addressOk = false;
                    continue;
                }
                peanuts::gpu::TegraGpuBufferValidation::ValidatedRange mapped{};
                if (!buffers_.validateVertexFetch(stream.address, draw.first, draw.count,
                                                  stream.stride, attr.offset, width, mapped)) {
                    addressOk = false;
                    continue;
                }
                ++item.validatedVertexStreams;
            }
        }
        item.vertexBindingsComplete = vertexOk && item.activeAttributes > 0;

        if (draw.indexed) {
            if (!ib.addressValid || !ib.limitValid || !ib.sizeValid ||
                ib.limitAddress < ib.address) {
                indexOk = false;
            } else {
                const uint64_t span = ib.limitAddress - ib.address;
                if (span == std::numeric_limits<uint64_t>::max()) {
                    indexOk = false;
                } else {
                    item.indexBufferBytes = span + 1;
                    peanuts::gpu::TegraGpuBufferValidation::ValidatedRange mapped{};
                    indexOk = buffers_.validateIndexRange(ib.address,
                                                           item.indexBufferBytes, 1, mapped);
                }
            }
            if (draw.indexElementBytes == 0) indexOk = false;
            item.indexBufferMapped = indexOk;
        } else {
            item.indexBufferMapped = true;
        }

        item.vertexFetchRangesValidated = !draw.indexed && item.vertexBindingsComplete &&
                                          addressOk && item.validatedVertexStreams > 0;
        item.allReferencedAddressesMapped = item.vertexFetchRangesValidated && indexOk;
        if (!item.vertexBindingsComplete) item.status = "incompleteOrUnsupportedVertexBindings";
        else if (draw.indexed && indexOk) item.status = "indexedVertexFetchRangeUnresolved";
        else if (!addressOk) item.status = "vertexFetchRangeNotMapped";
        else if (!indexOk) item.status = "indexBufferRangeNotMapped";
        else item.status = "vertexFetchRangesValidated";
        candidate.push_back(item);
    }

    if (candidate.empty()) { error_ = "noDrawsForSubchannel"; return false; }
    output.swap(candidate);
    return true;
}

} // namespace peanuts::maxwell
