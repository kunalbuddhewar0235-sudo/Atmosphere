#include "maxwell_render_state_capture.h"
#include <limits>

namespace peanuts::maxwell {
namespace {
void assign(RawMaxwellMethodValue& field, uint32_t value) { field.raw = value; field.valid = true; }
}

bool MaxwellRenderStateCapture::captureMethod(MaxwellRenderStateSnapshot& state,
                                               uint16_t method, uint32_t value) {
    if (method >= 0x0800u && method < 0x0a00u) {
        const uint16_t relative = static_cast<uint16_t>(method - 0x0800u);
        const size_t index = relative / 0x40u;
        const uint16_t slot = relative % 0x40u;
        if (index >= kColorTargets) return false;
        auto& target = state.colorTargets[index];
        switch (slot) {
            case 0x00: assign(target.addressUpper, value); return true;
            case 0x04: assign(target.addressLower, value); return true;
            case 0x08: assign(target.width, value); return true;
            case 0x0c: assign(target.height, value); return true;
            case 0x10: assign(target.format, value); return true;
            case 0x14: assign(target.memoryLayout, value); return true;
            case 0x18: assign(target.thirdDimension, value); return true;
            case 0x1c: assign(target.arrayPitch, value); return true;
            case 0x20: assign(target.layerOffset, value); return true;
            default: return false;
        }
    }
    if (method >= 0x0a00u && method < 0x0c00u) {
        const uint16_t relative = static_cast<uint16_t>(method - 0x0a00u);
        const size_t index = relative / 0x20u;
        const uint16_t slot = relative % 0x20u;
        if (index >= kViewports) return false;
        auto& viewport = state.viewportTransforms[index];
        switch (slot) {
            case 0x00: assign(viewport.scaleX, value); return true;
            case 0x04: assign(viewport.scaleY, value); return true;
            case 0x08: assign(viewport.scaleZ, value); return true;
            case 0x0c: assign(viewport.offsetX, value); return true;
            case 0x10: assign(viewport.offsetY, value); return true;
            case 0x14: assign(viewport.offsetZ, value); return true;
            case 0x18: assign(viewport.coordinateSwizzle, value); return true;
            case 0x1c: assign(viewport.snapGridPrecision, value); return true;
            default: return false;
        }
    }
    if (method >= 0x0c00u && method < 0x0d00u) {
        const uint16_t relative = static_cast<uint16_t>(method - 0x0c00u);
        const size_t index = relative / 0x10u;
        const uint16_t slot = relative % 0x10u;
        if (index >= kViewports) return false;
        auto& clip = state.viewportClips[index];
        switch (slot) {
            case 0x00: assign(clip.horizontal, value); return true;
            case 0x04: assign(clip.vertical, value); return true;
            case 0x08: assign(clip.minZ, value); return true;
            case 0x0c: assign(clip.maxZ, value); return true;
            default: return false;
        }
    }
    if (method >= 0x0d00u && method < 0x0d40u) {
        const uint16_t relative = static_cast<uint16_t>(method - 0x0d00u);
        const size_t index = relative / 0x08u;
        const uint16_t slot = relative % 0x08u;
        if (index >= kWindowClips) return false;
        auto& clip = state.windowClips[index];
        if (slot == 0x00) { assign(clip.horizontal, value); return true; }
        if (slot == 0x04) { assign(clip.vertical, value); return true; }
        return false;
    }
    if (method >= 0x0e00u && method < 0x0f00u) {
        const uint16_t relative = static_cast<uint16_t>(method - 0x0e00u);
        const size_t index = relative / 0x10u;
        const uint16_t slot = relative % 0x10u;
        if (index >= kScissors) return false;
        auto& scissor = state.scissors[index];
        switch (slot) {
            case 0x00: assign(scissor.enable, value); return true;
            case 0x04: assign(scissor.horizontal, value); return true;
            case 0x08: assign(scissor.vertical, value); return true;
            default: return false;
        }
    }
    switch (method) {
        case render_method::viewportZClip: assign(state.viewportZClip, value); return true;
        case render_method::viewportPixel: assign(state.viewportPixel, value); return true;
        case render_method::viewportScaleOffset: assign(state.viewportScaleOffset, value); return true;
        case render_method::viewportClipControl: assign(state.viewportClipControl, value); return true;
        default: return false;
    }
}

MaxwellRenderStateCaptureReport MaxwellRenderStateCapture::applyWrite(const MethodWrite& write) {
    MaxwellRenderStateCaptureReport report{};
    if (write.subchannel >= kSubchannels || write.method > 0x7ffcu || (write.method & 3u) != 0) {
        report.error = "invalidRenderStateMethodWrite";
        return report;
    }
    if (writeCount_ == std::numeric_limits<size_t>::max()) {
        report.error = "renderStateWriteCountOverflow";
        return report;
    }
    auto& subchannel = subchannels_[write.subchannel];
    report.writes = 1;
    if (write.method == 0x0000u) {
        subchannel.objectClass = static_cast<uint16_t>(write.value & 0xffffu);
        report.classBindings = 1;
    } else if (subchannel.objectClass == kRenderCaptureMaxwellBClassId &&
               captureMethod(subchannel, write.method, write.value)) {
        report.recognizedRenderWrites = 1;
    }
    ++writeCount_;
    report.ok = true;
    return report;
}

MaxwellRenderStateCaptureReport MaxwellRenderStateCapture::apply(const DecodeResult& decoded, size_t maxWrites) {
    MaxwellRenderStateCaptureReport report{};
    if (!decoded.ok) { report.error = "decodeResultNotSuccessful"; return report; }
    if (decoded.writes.size() > maxWrites) { report.error = "renderStateWriteLimitExceeded"; return report; }
    MaxwellRenderStateCapture candidate = *this;
    for (const auto& write : decoded.writes) {
        const auto one = candidate.applyWrite(write);
        if (!one.ok) { report.error = one.error; return report; }
        ++report.writes;
        report.classBindings += one.classBindings;
        report.recognizedRenderWrites += one.recognizedRenderWrites;
    }
    *this = candidate;
    report.ok = true;
    return report;
}

uint16_t MaxwellRenderStateCapture::objectClass(uint8_t c) const { return c < kSubchannels ? subchannels_[c].objectClass : 0; }
const RawColorTargetState& MaxwellRenderStateCapture::colorTarget(uint8_t c, uint8_t i) const { static const RawColorTargetState e{}; return c < kSubchannels && i < kColorTargets ? subchannels_[c].colorTargets[i] : e; }
const RawViewportTransformState& MaxwellRenderStateCapture::viewportTransform(uint8_t c, uint8_t i) const { static const RawViewportTransformState e{}; return c < kSubchannels && i < kViewports ? subchannels_[c].viewportTransforms[i] : e; }
const RawViewportClipState& MaxwellRenderStateCapture::viewportClip(uint8_t c, uint8_t i) const { static const RawViewportClipState e{}; return c < kSubchannels && i < kViewports ? subchannels_[c].viewportClips[i] : e; }
const RawWindowClipState& MaxwellRenderStateCapture::windowClip(uint8_t c, uint8_t i) const { static const RawWindowClipState e{}; return c < kSubchannels && i < kWindowClips ? subchannels_[c].windowClips[i] : e; }
const RawScissorState& MaxwellRenderStateCapture::scissor(uint8_t c, uint8_t i) const { static const RawScissorState e{}; return c < kSubchannels && i < kScissors ? subchannels_[c].scissors[i] : e; }
const RawMaxwellMethodValue& MaxwellRenderStateCapture::viewportZClip(uint8_t c) const { static const RawMaxwellMethodValue e{}; return c < kSubchannels ? subchannels_[c].viewportZClip : e; }
const RawMaxwellMethodValue& MaxwellRenderStateCapture::viewportPixel(uint8_t c) const { static const RawMaxwellMethodValue e{}; return c < kSubchannels ? subchannels_[c].viewportPixel : e; }
const RawMaxwellMethodValue& MaxwellRenderStateCapture::viewportScaleOffset(uint8_t c) const { static const RawMaxwellMethodValue e{}; return c < kSubchannels ? subchannels_[c].viewportScaleOffset : e; }
const RawMaxwellMethodValue& MaxwellRenderStateCapture::viewportClipControl(uint8_t c) const { static const RawMaxwellMethodValue e{}; return c < kSubchannels ? subchannels_[c].viewportClipControl : e; }
MaxwellRenderStateSnapshot MaxwellRenderStateCapture::snapshot(uint8_t c) const { return c < kSubchannels ? subchannels_[c] : MaxwellRenderStateSnapshot{}; }
void MaxwellRenderStateCapture::clear() { subchannels_ = {}; writeCount_ = 0; }

} // namespace peanuts::maxwell
