#include "maxwell_draw_state_validation.h"
#include <limits>

namespace peanuts::maxwell {
namespace {
uint8_t attributeWidth(uint8_t f) {
    switch (f) {
        case 0x01: return 16;
        case 0x02: return 12;
        case 0x03: case 0x04: return 8;
        case 0x05: return 6;
        case 0x2f: case 0x0a: case 0x33: case 0x30: case 0x31: case 0x0f:
        case 0x12: return 4;
        case 0x13: return 3;
        case 0x32: case 0x18: case 0x1b: return 2;
        case 0x1d: case 0x34: return 1;
        default: return 0;
    }
}
}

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

        for (uint8_t bank = 0; bank < 2; ++bank) {
            for (uint8_t attribute = 0; attribute < 16; ++attribute) {
                const auto& attr = state_.vertexAttribute(subchannel, bank != 0, attribute);
                if (!attr.valid || !attr.active) continue;
                ++item.activeAttributes;
                if (attr.stream >= 16) { vertexOk = false; continue; }
                const auto& stream = state_.vertexStream(subchannel, bank != 0, attr.stream);
                const uint8_t width = attributeWidth(attr.componentFormat);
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
                // LIMIT_ADDRESS inclusivity is not established by the available
                // class-header evidence. Validate only the strict common range
                // [base, limit); this may undercount an inclusive final byte but
                // never assumes that byte is accessible.
                item.indexBufferBytes = ib.limitAddress - ib.address;
                peanuts::gpu::TegraGpuBufferValidation::ValidatedRange mapped{};
                indexOk = item.indexBufferBytes > 0 &&
                    buffers_.validateIndexRange(ib.address, item.indexBufferBytes,
                                                draw.indexElementBytes, mapped);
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
