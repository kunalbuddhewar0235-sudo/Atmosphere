#include "maxwell_render_state_capture.h"

namespace peanuts::maxwell {
namespace {

void copyReport(const PeanutsMaxwellRenderStateCaptureReport& source,
                MaxwellRenderStateCaptureReport& destination) {
    destination.ok = source.ok != 0;
    destination.writes = static_cast<size_t>(source.writes);
    destination.classBindings = static_cast<size_t>(source.classBindings);
    destination.recognizedRenderWrites =
        static_cast<size_t>(source.recognizedRenderWrites);
}

const char* captureError(int32_t status) {
    switch (status) {
        case PEANUTS_MAXWELL_RENDER_STATE_INVALID_POINTER:
            return "invalidRenderStatePointer";
        case PEANUTS_MAXWELL_RENDER_STATE_INVALID_METHOD_WRITE:
            return "invalidRenderStateMethodWrite";
        case PEANUTS_MAXWELL_RENDER_STATE_WRITE_COUNT_OVERFLOW:
            return "renderStateWriteCountOverflow";
        case PEANUTS_MAXWELL_RENDER_STATE_WRITE_LIMIT_EXCEEDED:
            return "renderStateWriteLimitExceeded";
        default:
            return "unknownRustRenderStateCaptureStatus";
    }
}

} // namespace

MaxwellRenderStateCaptureReport MaxwellRenderStateCapture::applyWrite(
    const MethodWrite& write) {
    MaxwellRenderStateCaptureReport report{};
    PeanutsMaxwellRenderStateCaptureReport rustReport{};
    const int32_t status = peanuts_maxwell_render_state_apply_write(
        &state_, &write, &rustReport);
    copyReport(rustReport, report);
    if (status != PEANUTS_MAXWELL_RENDER_STATE_OK) {
        report.ok = false;
        report.error = captureError(status);
        return report;
    }
    report.ok = true;
    return report;
}

MaxwellRenderStateCaptureReport MaxwellRenderStateCapture::apply(
    const DecodeResult& decoded, size_t maxWrites) {
    MaxwellRenderStateCaptureReport report{};
    if (!decoded.ok) {
        report.error = "decodeResultNotSuccessful";
        return report;
    }

    PeanutsMaxwellRenderStateCaptureReport rustReport{};
    const int32_t status = peanuts_maxwell_render_state_apply_batch(
        &state_, decoded.writes.data(), decoded.writes.size(), maxWrites,
        &rustReport);
    copyReport(rustReport, report);
    if (status != PEANUTS_MAXWELL_RENDER_STATE_OK) {
        report.ok = false;
        report.error = captureError(status);
        return report;
    }
    report.ok = true;
    return report;
}

uint16_t MaxwellRenderStateCapture::objectClass(uint8_t subchannel) const {
    return subchannel < kSubchannels
        ? state_.subchannels[subchannel].objectClass : 0;
}

const RawColorTargetState& MaxwellRenderStateCapture::colorTarget(
    uint8_t subchannel, uint8_t index) const {
    static const RawColorTargetState empty{};
    if (subchannel >= kSubchannels || index >= kColorTargets) return empty;
    return state_.subchannels[subchannel].colorTargets[index];
}

const RawViewportTransformState& MaxwellRenderStateCapture::viewportTransform(
    uint8_t subchannel, uint8_t index) const {
    static const RawViewportTransformState empty{};
    if (subchannel >= kSubchannels || index >= kViewports) return empty;
    return state_.subchannels[subchannel].viewportTransforms[index];
}

const RawViewportClipState& MaxwellRenderStateCapture::viewportClip(
    uint8_t subchannel, uint8_t index) const {
    static const RawViewportClipState empty{};
    if (subchannel >= kSubchannels || index >= kViewports) return empty;
    return state_.subchannels[subchannel].viewportClips[index];
}

const RawWindowClipState& MaxwellRenderStateCapture::windowClip(
    uint8_t subchannel, uint8_t index) const {
    static const RawWindowClipState empty{};
    if (subchannel >= kSubchannels || index >= kWindowClips) return empty;
    return state_.subchannels[subchannel].windowClips[index];
}

const RawScissorState& MaxwellRenderStateCapture::scissor(
    uint8_t subchannel, uint8_t index) const {
    static const RawScissorState empty{};
    if (subchannel >= kSubchannels || index >= kScissors) return empty;
    return state_.subchannels[subchannel].scissors[index];
}

const RawMaxwellMethodValue& MaxwellRenderStateCapture::viewportZClip(
    uint8_t subchannel) const {
    static const RawMaxwellMethodValue empty{};
    return subchannel < kSubchannels
        ? state_.subchannels[subchannel].viewportZClip : empty;
}

const RawMaxwellMethodValue& MaxwellRenderStateCapture::viewportPixel(
    uint8_t subchannel) const {
    static const RawMaxwellMethodValue empty{};
    return subchannel < kSubchannels
        ? state_.subchannels[subchannel].viewportPixel : empty;
}

const RawMaxwellMethodValue& MaxwellRenderStateCapture::viewportScaleOffset(
    uint8_t subchannel) const {
    static const RawMaxwellMethodValue empty{};
    return subchannel < kSubchannels
        ? state_.subchannels[subchannel].viewportScaleOffset : empty;
}

const RawMaxwellMethodValue& MaxwellRenderStateCapture::viewportClipControl(
    uint8_t subchannel) const {
    static const RawMaxwellMethodValue empty{};
    return subchannel < kSubchannels
        ? state_.subchannels[subchannel].viewportClipControl : empty;
}

MaxwellRenderStateSnapshot MaxwellRenderStateCapture::snapshot(
    uint8_t subchannel) const {
    return subchannel < kSubchannels
        ? state_.subchannels[subchannel] : MaxwellRenderStateSnapshot{};
}

void MaxwellRenderStateCapture::clear() {
    (void)peanuts_maxwell_render_state_clear(&state_);
}

} // namespace peanuts::maxwell
