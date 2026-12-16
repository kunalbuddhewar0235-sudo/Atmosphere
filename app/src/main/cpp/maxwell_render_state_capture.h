#pragma once

#include "maxwell_decoder.h"

#include <array>
#include <cstddef>
#include <cstdint>
#include <string>

namespace peanuts::maxwell {

constexpr uint16_t kRenderCaptureMaxwellBClassId = 0xB197;

namespace render_method {
constexpr uint16_t colorTargetAddressUpper(uint32_t i) { return static_cast<uint16_t>(0x0800u + i * 0x40u); }
constexpr uint16_t colorTargetAddressLower(uint32_t i) { return static_cast<uint16_t>(0x0804u + i * 0x40u); }
constexpr uint16_t colorTargetWidth(uint32_t i) { return static_cast<uint16_t>(0x0808u + i * 0x40u); }
constexpr uint16_t colorTargetHeight(uint32_t i) { return static_cast<uint16_t>(0x080cu + i * 0x40u); }
constexpr uint16_t colorTargetFormat(uint32_t i) { return static_cast<uint16_t>(0x0810u + i * 0x40u); }
constexpr uint16_t colorTargetMemoryLayout(uint32_t i) { return static_cast<uint16_t>(0x0814u + i * 0x40u); }
constexpr uint16_t colorTargetThirdDimension(uint32_t i) { return static_cast<uint16_t>(0x0818u + i * 0x40u); }
constexpr uint16_t colorTargetArrayPitch(uint32_t i) { return static_cast<uint16_t>(0x081cu + i * 0x40u); }
constexpr uint16_t colorTargetLayerOffset(uint32_t i) { return static_cast<uint16_t>(0x0820u + i * 0x40u); }
constexpr uint16_t viewportScaleX(uint32_t i) { return static_cast<uint16_t>(0x0a00u + i * 0x20u); }
constexpr uint16_t viewportScaleY(uint32_t i) { return static_cast<uint16_t>(0x0a04u + i * 0x20u); }
constexpr uint16_t viewportScaleZ(uint32_t i) { return static_cast<uint16_t>(0x0a08u + i * 0x20u); }
constexpr uint16_t viewportOffsetX(uint32_t i) { return static_cast<uint16_t>(0x0a0cu + i * 0x20u); }
constexpr uint16_t viewportOffsetY(uint32_t i) { return static_cast<uint16_t>(0x0a10u + i * 0x20u); }
constexpr uint16_t viewportOffsetZ(uint32_t i) { return static_cast<uint16_t>(0x0a14u + i * 0x20u); }
constexpr uint16_t viewportCoordinateSwizzle(uint32_t i) { return static_cast<uint16_t>(0x0a18u + i * 0x20u); }
constexpr uint16_t viewportSnapGridPrecision(uint32_t i) { return static_cast<uint16_t>(0x0a1cu + i * 0x20u); }
constexpr uint16_t viewportClipHorizontal(uint32_t i) { return static_cast<uint16_t>(0x0c00u + i * 0x10u); }
constexpr uint16_t viewportClipVertical(uint32_t i) { return static_cast<uint16_t>(0x0c04u + i * 0x10u); }
constexpr uint16_t viewportClipMinZ(uint32_t i) { return static_cast<uint16_t>(0x0c08u + i * 0x10u); }
constexpr uint16_t viewportClipMaxZ(uint32_t i) { return static_cast<uint16_t>(0x0c0cu + i * 0x10u); }
constexpr uint16_t windowClipHorizontal(uint32_t i) { return static_cast<uint16_t>(0x0d00u + i * 0x08u); }
constexpr uint16_t windowClipVertical(uint32_t i) { return static_cast<uint16_t>(0x0d04u + i * 0x08u); }
constexpr uint16_t scissorEnable(uint32_t i) { return static_cast<uint16_t>(0x0e00u + i * 0x10u); }
constexpr uint16_t scissorHorizontal(uint32_t i) { return static_cast<uint16_t>(0x0e04u + i * 0x10u); }
constexpr uint16_t scissorVertical(uint32_t i) { return static_cast<uint16_t>(0x0e08u + i * 0x10u); }
constexpr uint16_t viewportZClip = 0x0d7c;
constexpr uint16_t viewportPixel = 0x1924;
constexpr uint16_t viewportScaleOffset = 0x192c;
constexpr uint16_t viewportClipControl = 0x193c;
} // namespace render_method

struct RawMaxwellMethodValue { uint32_t raw = 0; bool valid = false; };
struct RawColorTargetState {
    RawMaxwellMethodValue addressUpper, addressLower, width, height, format;
    RawMaxwellMethodValue memoryLayout, thirdDimension, arrayPitch, layerOffset;
};
struct RawViewportTransformState {
    RawMaxwellMethodValue scaleX, scaleY, scaleZ, offsetX, offsetY, offsetZ;
    RawMaxwellMethodValue coordinateSwizzle, snapGridPrecision;
};
struct RawViewportClipState { RawMaxwellMethodValue horizontal, vertical, minZ, maxZ; };
struct RawWindowClipState { RawMaxwellMethodValue horizontal, vertical; };
struct RawScissorState { RawMaxwellMethodValue enable, horizontal, vertical; };

// Immutable-by-convention snapshot copied at each draw trigger.
struct MaxwellRenderStateSnapshot {
    uint16_t objectClass = 0;
    std::array<RawColorTargetState, 8> colorTargets{};
    std::array<RawViewportTransformState, 16> viewportTransforms{};
    std::array<RawViewportClipState, 16> viewportClips{};
    std::array<RawWindowClipState, 8> windowClips{};
    std::array<RawScissorState, 16> scissors{};
    RawMaxwellMethodValue viewportZClip, viewportPixel, viewportScaleOffset, viewportClipControl;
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

    MaxwellRenderStateCaptureReport apply(const DecodeResult& decoded, size_t maxWrites = 65536u);
    MaxwellRenderStateCaptureReport applyWrite(const MethodWrite& write);

    uint16_t objectClass(uint8_t subchannel) const;
    const RawColorTargetState& colorTarget(uint8_t subchannel, uint8_t index) const;
    const RawViewportTransformState& viewportTransform(uint8_t subchannel, uint8_t index) const;
    const RawViewportClipState& viewportClip(uint8_t subchannel, uint8_t index) const;
    const RawWindowClipState& windowClip(uint8_t subchannel, uint8_t index) const;
    const RawScissorState& scissor(uint8_t subchannel, uint8_t index) const;
    const RawMaxwellMethodValue& viewportZClip(uint8_t subchannel) const;
    const RawMaxwellMethodValue& viewportPixel(uint8_t subchannel) const;
    const RawMaxwellMethodValue& viewportScaleOffset(uint8_t subchannel) const;
    const RawMaxwellMethodValue& viewportClipControl(uint8_t subchannel) const;
    MaxwellRenderStateSnapshot snapshot(uint8_t subchannel) const;
    size_t writeCount() const { return writeCount_; }
    void clear();

private:
    static bool captureMethod(MaxwellRenderStateSnapshot& state, uint16_t method, uint32_t value);
    std::array<MaxwellRenderStateSnapshot, kSubchannels> subchannels_{};
    size_t writeCount_ = 0;
};
} // namespace peanuts::maxwell
