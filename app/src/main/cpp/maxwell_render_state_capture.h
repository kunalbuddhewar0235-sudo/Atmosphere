#pragma once

#include "maxwell_decoder.h"
#include "peanuts_rust_core_ffi.h"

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

// These aliases are Rust-owned repr(C) records. Raw method bits and validity
// flags are preserved without format conversion or Vulkan interpretation.
using RawMaxwellMethodValue = PeanutsMaxwellRawMethodValue;
using RawColorTargetState = PeanutsMaxwellRawColorTargetState;
using RawViewportTransformState = PeanutsMaxwellRawViewportTransformState;
using RawViewportClipState = PeanutsMaxwellRawViewportClipState;
using RawWindowClipState = PeanutsMaxwellRawWindowClipState;
using RawScissorState = PeanutsMaxwellRawScissorState;
using MaxwellRenderStateSnapshot = PeanutsMaxwellRenderStateSnapshot;

struct MaxwellRenderStateCaptureReport {
    bool ok = false;
    std::string error;
    size_t writes = 0;
    size_t classBindings = 0;
    size_t recognizedRenderWrites = 0;
};

// Compatibility façade over the Rust-owned capture state. It deliberately
// remains copyable: MaxwellBState uses candidate copies to keep draw processing
// transactional and snapshots the state at the exact draw trigger.
class MaxwellRenderStateCapture {
public:
    static constexpr size_t kSubchannels = 8;
    static constexpr size_t kColorTargets = 8;
    static constexpr size_t kViewports = 16;
    static constexpr size_t kWindowClips = 8;
    static constexpr size_t kScissors = 16;

    MaxwellRenderStateCaptureReport apply(const DecodeResult& decoded,
                                          size_t maxWrites = 65536u);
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
    size_t writeCount() const { return static_cast<size_t>(state_.writeCount); }
    void clear();

private:
    PeanutsMaxwellRenderStateCaptureState state_{};
};

static_assert(sizeof(RawMaxwellMethodValue) == 8,
              "Rust raw render method-value layout mismatch");
static_assert(sizeof(MaxwellRenderStateSnapshot) == 2660,
              "Rust Maxwell render-state snapshot layout mismatch");
static_assert(sizeof(PeanutsMaxwellRenderStateCaptureState) == 21288,
              "Rust Maxwell render-state capture layout mismatch");

} // namespace peanuts::maxwell
