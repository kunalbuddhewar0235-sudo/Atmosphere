#include "maxwell_b_state.h"
#include <new>

namespace peanuts::maxwell {
namespace {
constexpr uint16_t kDrawArraysCount = 0x0d78;
constexpr uint16_t kDrawElementsCount = 0x17e0;

const char* drawValidationError(std::int32_t status) {
    switch (status) {
        case PEANUTS_MAXWELL_DRAW_VALIDATION_ZERO_ARRAY_COUNT: return "zeroArrayDrawCount";
        case PEANUTS_MAXWELL_DRAW_VALIDATION_ZERO_INDEXED_COUNT: return "zeroIndexedDrawCount";
        case PEANUTS_MAXWELL_DRAW_VALIDATION_MISSING_VERTEX_BEGIN: return "missingVertexBeginGl";
        case PEANUTS_MAXWELL_DRAW_VALIDATION_MISSING_ARRAY_FIRST: return "missingDrawArraysFirst";
        case PEANUTS_MAXWELL_DRAW_VALIDATION_MISSING_ELEMENTS_FIRST: return "missingDrawElementsFirst";
        case PEANUTS_MAXWELL_DRAW_VALIDATION_INCOMPLETE_INDEX_BUFFER: return "incompleteIndexBufferState";
        case PEANUTS_MAXWELL_DRAW_VALIDATION_INVALID_INDEX_ELEMENT_SIZE: return "invalidIndexElementSize";
        case PEANUTS_MAXWELL_DRAW_VALIDATION_INDEX_ARITHMETIC_OVERFLOW: return "indexedDrawArithmeticOverflow";
        case PEANUTS_MAXWELL_DRAW_VALIDATION_INDEX_EXCEEDS_CONSERVATIVE_LIMIT: return "indexedDrawExceedsConservativeLimit";
        case PEANUTS_MAXWELL_DRAW_VALIDATION_DRAW_EVENT_LIMIT_EXCEEDED: return "drawEventLimitExceeded";
        default: return "invalidMethodWrite";
    }
}
}

MaxwellBReport MaxwellBState::apply(const DecodeResult& decoded, size_t maxEvents,
                                    MaxwellRenderStateCapture* renderState) {
    MaxwellBReport report;
    if (!decoded.ok) { report.error = "decodeResultNotSuccessful"; return report; }
    if (decoded.writes.size() > maxEvents) { report.error = "stateEventLimitExceeded"; return report; }

    // Apply transactionally: a malformed draw must not partially commit state.
    MaxwellBState next = *this;
    MaxwellRenderStateCapture nextRenderState = renderState
        ? *renderState : MaxwellRenderStateCapture{};
    for (const auto& w : decoded.writes) {
        if (w.subchannel > 7 || w.method > 0x7ffcu || (w.method & 3u)) {
            report.error = "invalidMethodWrite"; return report;
        }
        bool renderWriteRecognized = false;
        if (renderState) {
            const auto captured = nextRenderState.applyWrite(w);
            if (!captured.ok) { report.error = captured.error; return report; }
            renderWriteRecognized = captured.recognizedRenderWrites != 0;
            report.renderStateWrites += captured.recognizedRenderWrites;
        }
        auto& s = next.core_.subchannels[w.subchannel];
        ++report.writes;
        const auto registerStatus = peanuts_maxwell_b_state_apply_register_write(
            &next.core_, w.subchannel, w.method, w.value);
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_INVALID_INDEX_ELEMENT_SIZE) {
            report.error = "invalidIndexElementSize"; return report;
        }
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_INVALID_VERTEX_BEGIN_PRIMITIVE) {
            report.error = "invalidVertexBeginPrimitive"; return report;
        }
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_INVALID_METHOD_WRITE ||
            registerStatus == PEANUTS_MAXWELL_B_STATE_INVALID_POINTER) {
            report.error = "invalidMethodWrite"; return report;
        }
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_CLASS_BINDING) {
            ++report.classBindings; ++report.recognized; continue;
        }
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_UNHANDLED) {
            if (!renderWriteRecognized) ++report.unhandled;
            continue;
        }
        if (registerStatus != PEANUTS_MAXWELL_B_STATE_RECOGNIZED) {
            report.error = "invalidMethodWrite"; return report;
        }
        if (w.method != kDrawArraysCount && w.method != kDrawElementsCount) {
            ++report.recognized;
            continue;
        }

        auto& ib = s.index;
        const bool indexed = w.method == kDrawElementsCount;
        PeanutsMaxwellDrawValidationInput validation{};
        validation.indexed = indexed ? 1u : 0u;
        validation.first_valid = indexed
            ? (s.drawElementsFirstValid ? 1u : 0u)
            : (s.drawArraysFirstValid ? 1u : 0u);
        validation.vertex_begin_valid = s.vertexBeginValid ? 1u : 0u;
        validation.index_address_valid = ib.addressValid ? 1u : 0u;
        validation.index_limit_valid = ib.limitValid ? 1u : 0u;
        validation.index_size_valid = ib.sizeValid ? 1u : 0u;
        validation.index_element_size = static_cast<std::uint8_t>(ib.elementSize);
        validation.first = indexed ? s.drawElementsFirst : s.drawArraysFirst;
        validation.count = w.value;
        validation.vertex_begin_value = s.vertexBeginValue;
        validation.draw_count = static_cast<std::uint32_t>(next.drawCount_);
        validation.max_draw_count = static_cast<std::uint32_t>(next.draws_.size());
        validation.index_address = ib.address;
        validation.index_limit_address = ib.limitAddress;

        PeanutsMaxwellDrawValidationResult derived{};
        const auto validationStatus = peanuts_maxwell_b_validate_draw(&validation, &derived);
        if (validationStatus != PEANUTS_MAXWELL_DRAW_VALIDATION_OK) {
            report.error = drawValidationError(validationStatus);
            return report;
        }

        DrawCommand draw{};
        draw.indexed = indexed;
        draw.first = validation.first;
        draw.count = validation.count;
        draw.topology = static_cast<uint8_t>(derived.topology);
        draw.instanceSubsequent = derived.instance_subsequent != 0;
        draw.subchannel = w.subchannel;
        if (indexed) {
            draw.indexGpuAddress = ib.address;
            draw.indexLimitAddress = ib.limitAddress;
            draw.indexElementBytes = static_cast<uint8_t>(derived.index_element_bytes);
        }

        // A draw consumes the vertex-input registers as they exist at its
        // trigger point, not the final values after the whole batch.
        try {
            auto vertexInput = std::make_shared<DrawVertexInputSnapshot>();
            for (size_t i = 0; i < vertexInput->vertexStreams.size(); ++i) {
                vertexInput->vertexStreams[i] = s.vertexArrays[i];
            }
            for (size_t i = 0; i < vertexInput->vertexAttributes.size(); ++i) {
                vertexInput->vertexAttributes[i] = s.attributes[i];
            }
            draw.vertexInput = std::move(vertexInput);
            if (renderState) {
                draw.renderState = std::make_shared<const MaxwellRenderStateSnapshot>(
                    nextRenderState.snapshot(w.subchannel));
            }
        } catch (const std::bad_alloc&) {
            report.error = "drawStateSnapshotAllocationFailed";
            return report;
        }
        next.draws_[next.drawCount_++] = std::move(draw);
        ++report.draws;
        ++report.recognized;
        continue;
    }
    next.writeCount_ += report.writes;
    *this = next;
    if (renderState) *renderState = nextRenderState;
    report.ok = true;
    return report;
}

uint16_t MaxwellBState::objectClass(uint8_t c) const { return c < 8 ? core_.subchannels[c].objectClass : 0; }
const IndexBufferState& MaxwellBState::indexBuffer(uint8_t c) const {
    static const IndexBufferState empty{};
    return c < 8 ? core_.subchannels[c].index : empty;
}
const VertexStreamState& MaxwellBState::vertexStream(uint8_t c, uint8_t i) const {
    static const VertexStreamState empty{};
    if (c >= 8 || i >= 16) return empty;
    return core_.subchannels[c].vertexArrays[i];
}
const VertexAttributeState& MaxwellBState::vertexAttribute(uint8_t c, uint8_t i) const {
    static const VertexAttributeState empty{};
    if (c >= 8 || i >= 32) return empty;
    return core_.subchannels[c].attributes[i];
}
void MaxwellBState::clear() {
    (void)peanuts_maxwell_b_state_clear(&core_);
    draws_ = {};
    drawCount_ = 0;
    writeCount_ = 0;
}
void MaxwellBState::clearDrawCommands() { draws_ = {}; drawCount_ = 0; }
}
