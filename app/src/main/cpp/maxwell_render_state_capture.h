#pragma once

#include "maxwell_decoder.h"

#include <array>
#include <cstddef>
#include <cstdint>
#include <string>

namespace peanuts::maxwell {

constexpr uint16_t kRenderCaptureMaxwellBClassId = 0xB197;

namespace render_method {

// Byte-addressed Maxwell B197 method offsets sourced from NVIDIA's clb197.h.
// These are method addresses, not MMIO registers or Vulkan format identifiers.
constexpr uint16_t colorTargetAddressUpper(uint32_t index) {
    return static_cast<uint16_t>(0x0800u + index * 0x40u);
}
constexpr uint16_t colorTargetAddressLower(uint32_t index) {
    return static_cast<uint16_t>(0x0804u + index * 0x40u);
}
constexpr uint16_t colorTargetWidth(uint32_t index) {
    return static_cast<uint16_t>(0x0808u + index * 0x40u);
}
constexpr uint16_t colorTargetHeight(uint32_t index) {
    return static_cast<uint16_t>(0x080cu + index * 0x40u);
}
constexpr uint16_t colorTargetFormat(uint32_t index) {
    return static_cast<uint16_t>(0x0810u + index * 0x40u);
}
constexpr uint16_t colorTargetMemoryLayout(uint32_t index) {
    return static_cast<uint16_t>(0x0814u + index * 0x40u);
}
constexpr uint16_t colorTargetThirdDimension(uint32_t index) {
    return static_cast<uint16_t>(0x0818u + index * 0x40u);
}
constexpr uint16_t colorTargetArrayPitch(uint32_t index) {
    return static_cast<uint16_t>(0x081cu + index * 0x40u);
}
constexpr uint16_t colorTargetLayerOffset(uint32_t index) {
    return static_cast<uint16_t>(0x0820u + index * 0x40u);
}

constexpr uint16_t viewportScaleX(uint32_t index) {
    return static_cast<uint16_t>(0x0a00u + index * 0x20u);
}
constexpr uint16_t viewportScaleY(uint32_t index) {
    return static_cast<uint16_t>(0x0a04u + index * 0x20u);
}
constexpr uint16_t viewportScaleZ(uint32_t index) {
    return static_cast<uint16_t>(0x0a08u + index * 0x20u);
}
constexpr uint16_t viewportOffsetX(uint32_t index) {
    return static_cast<uint16_t>(0x0a0cu + index * 0x20u);
}
constexpr uint16_t viewportOffsetY(uint32_t index) {
    return static_cast<uint16_t>(0x0a10u + index * 0x20u);
}
constexpr uint16_t viewportOffsetZ(uint32_t index) {
    return static_cast<uint16_t>(0x0a14u + index * 0x20u);
}
constexpr uint16_t viewportCoordinateSwizzle(uint32_t index) {
    return static_cast<uint16_t>(0x0a18u + index * 0x20u);
}
constexpr uint16_t viewportSnapGridPrecision(uint32_t index) {
    return static_cast<uint16_t>(0x0a1cu + index * 0x20u);
}

constexpr uint16_t viewportClipHorizontal(uint32_t index) {
    return static_cast<uint16_t>(0x0c00u + index * 0x10u);
}
constexpr uint16_t viewportClipVertical(uint32_t index) {
    return static_cast<uint16_t>(0x0c04u + index * 0x10u);
}
constexpr uint16_t viewportClipMinZ(uint32_t index) {
    return static_cast<uint16_t>(0x0c08u + index * 0x10u);
}
constexpr uint16_t viewportClipMaxZ(uint32_t index) {
    return static_cast<uint16_t>(0x0c0cu + index * 0x10u);
}

constexpr uint16_t windowClipHorizontal(uint32_t index) {
    return static_cast<uint16_t>(0x0d00u + index * 0x08u);
}
constexpr uint16_t windowClipVertical(uint32_t index) {
    return static_cast<uint16_t>(0x0d04u + index * 0x08u);
}

constexpr uint16_t scissorEnable(uint32_t index) {
    return static_cast<uint16_t>(0x0e00u + index * 0x10u);
}
constexpr uint16_t scissorHorizontal(uint32_t index) {
    return static_cast<uint16_t>(0x0e04u + index * 0x10u);
}
constexpr uint16_t scissorVertical(uint32_t index) {
    return static_cast<uint16_t>(0x0e08u + index * 0x10u);
}

constexpr uint16_t viewportZClip = 0x0d7c;
constexpr uint16_t viewportPixel = 0x1924;
constexpr uint16_t viewportScaleOffset = 0x192c;
constexpr uint16_t viewportClipControl = 0x193c;

} // namespace render_method

// Raw payloads deliberately preserve the exact 32-bit method value. In
// particular, viewport float bit patterns and class-specific formats are not
// normalized, interpreted, or converted to Vulkan values in this phase.
struct RawMaxwellMethodValue {
    uint32_t raw = 0;
    bool valid = false;
};

struct RawColorTargetState {
    RawMaxwellMethodValue addressUpper;
    RawMaxwellMethodValue addressLower;
    RawMaxwellMethodValue width;
    RawMaxwellMethodValue height;
    RawMaxwellMethodValue format;
    RawMaxwellMethodValue memoryLayout;
    RawMaxwellMethodValue thirdDimension;
    RawMaxwellMethodValue arrayPitch;
    RawMaxwellMethodValue layerOffset;
};

struct RawViewportTransformState {
    RawMaxwellMethodValue scaleX;
    RawMaxwellMethodValue scaleY;
    RawMaxwellMethodValue scaleZ;
    RawMaxwellMethodValue offsetX;
    RawMaxwellMethodValue offsetY;
    RawMaxwellMethodValue offsetZ;
    RawMaxwellMethodValue coordinateSwizzle;
    RawMaxwellMethodValue snapGridPrecision;
};

struct RawViewportClipState {
    RawMaxwellMethodValue horizontal;
    RawMaxwellMethodValue vertical;
    RawMaxwellMethodValue minZ;
    RawMaxwellMethodValue maxZ;
};

struct RawWindowClipState {
    RawMaxwellMethodValue horizontal;
    RawMaxwellMethodValue vertical;
};

struct RawScissorState {
    RawMaxwellMethodValue enable;
    RawMaxwellMethodValue horizontal;
    RawMaxwellMethodValue vertical;
};

// Immutable-by-convention snapshot for a single B197 subchannel, copied at
// each draw trigger so later method writes cannot change earlier draws.
struct MaxwellRenderStateSnapshot {
    uint16_t objectClass = 0;
    std::array<RawColorTargetState, 8> colorTargets{};
    std::array<RawViewportTransformState, 16> viewportTransforms{};
    std::array<RawViewportClipState, 16> viewportClips{};
    std::array<RawWindowClipState, 8> windowClips{};
    std::array<RawScissorState, 16> scissors{};
    RawMaxwellMethodValue viewportZClip;
    RawMaxwellMethodValue viewportPixel;
    RawMaxwellMethodValue viewportScaleOffset;
    RawMaxwellMethodValue viewportClipControl;
};

struct MaxwellRenderStateCaptureReport {
    bool ok = false;
    std::string error;
    size_t writes = 0;
    size_t classBindings = 0;
    size_t recognizedRenderWrites = 0;
};

class MaxwellRenderStateCapture {
public:
    static constexpr size_t kSubchannels = 8;
    static constexpr size_t kColorTargets = 8;
    static constexpr size_t kViewports = 16;
    static constexpr size_t kWindowClips = 8;
    static constexpr size_t kScissors = 16;

    MaxwellRenderStateCaptureReport apply(const DecodeResult& decoded,
                                          size_t maxWrites = 65536u);
    // Applies one decoded write so a caller can preserve command-stream order.
    MaxwellRenderStateCaptureReport applyWrite(const MethodWrite& write);

    uint16_t objectClass(uint8_t subchannel) const;
    const RawColorTargetState& colorTarget(uint8_t subchannel,
                                           uint8_t index) const;
    const RawViewportTransformState& viewportTransform(uint8_t subchannel,
                                                         uint8_t index) const;
    const RawViewportClipState& viewportClip(uint8_t subchannel,
                                             uint8_t index) const;
    const RawWindowClipState& windowClip(uint8_t subchannel,
                                         uint8_t index) const;
    const RawScissorState& scissor(uint8_t subchannel, uint8_t index) const;

    const RawMaxwellMethodValue& viewportZClip(uint8_t subchannel) const;
    const RawMaxwellMethodValue& viewportPixel(uint8_t subchannel) const;
    const RawMaxwellMethodValue& viewportScaleOffset(uint8_t subchannel) const;
    const RawMaxwellMethodValue& viewportClipControl(uint8_t subchannel) const;

    MaxwellRenderStateSnapshot snapshot(uint8_t subchannel) const;
    size_t writeCount() const { return writeCount_; }
    void clear();

private:
    static bool captureMethod(MaxwellRenderStateSnapshot& state,
                              uint16_t method, uint32_t value);

    std::array<MaxwellRenderStateSnapshot, kSubchannels> subchannels_{};
    size_t writeCount_ = 0;
};

} // namespace peanuts::maxwell
