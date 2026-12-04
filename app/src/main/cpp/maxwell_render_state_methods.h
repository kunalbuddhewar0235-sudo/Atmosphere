#pragma once

#include <cstdint>

namespace peanuts::maxwell::render_state {

// Method offsets from NVIDIA's MAXWELL_B 3D class header (clb197.h).
// Offsets are byte method addresses, not MMIO register addresses.
// This file intentionally records only the independently verified subset
// needed to begin render-target and viewport/scissor state ingestion.

constexpr uint16_t kSetColorTargetA(uint32_t index) {
    return static_cast<uint16_t>(0x0800u + index * 64u);
}
constexpr uint16_t kSetColorTargetB(uint32_t index) {
    return static_cast<uint16_t>(0x0804u + index * 64u);
}
constexpr uint16_t kSetColorTargetWidth(uint32_t index) {
    return static_cast<uint16_t>(0x0808u + index * 64u);
}
constexpr uint16_t kSetColorTargetHeight(uint32_t index) {
    return static_cast<uint16_t>(0x080cu + index * 64u);
}
constexpr uint16_t kSetColorTargetFormat(uint32_t index) {
    return static_cast<uint16_t>(0x0810u + index * 64u);
}
constexpr uint16_t kSetColorTargetMemory(uint32_t index) {
    return static_cast<uint16_t>(0x0814u + index * 64u);
}
constexpr uint16_t kSetColorTargetThirdDimension(uint32_t index) {
    return static_cast<uint16_t>(0x0818u + index * 64u);
}
constexpr uint16_t kSetColorTargetArrayPitch(uint32_t index) {
    return static_cast<uint16_t>(0x081cu + index * 64u);
}
constexpr uint16_t kSetColorTargetLayer(uint32_t index) {
    return static_cast<uint16_t>(0x0820u + index * 64u);
}

constexpr uint32_t kColorTargetWidthMask = 0x0fffffffu; // bits 27:0
constexpr uint32_t kColorTargetHeightMask = 0x0001ffffu; // bits 16:0
constexpr uint32_t kColorTargetFormatMask = 0x000000ffu; // bits 7:0
constexpr uint32_t kColorTargetAddressUpperMask = 0x000000ffu; // bits 7:0

// Values are class-format enumerants, not Vulkan VkFormat values.
enum class ColorTargetFormat : uint8_t {
    Disabled = 0x00,
    R16G16B16A16 = 0xc6,
    RN16_GN16_BN16_AN16 = 0xc7,
    RS16_GS16_BS16_AS16 = 0xc8,
    RU16_GU16_BU16_AU16 = 0xc9,
    RF16_GF16_BF16_AF16 = 0xca,
    A8R8G8B8 = 0xcf,
    A2B10G10R10 = 0xd1,
    A8B8G8R8 = 0xd5,
    AN8BN8GN8RN8 = 0xd7,
    AS8BS8GS8RS8 = 0xd8,
    AU8BU8GU8RU8 = 0xd9,
    RF32 = 0xe5,
    R5G6B5 = 0xe8,
    R8 = 0xf3,
    RN8 = 0xf4,
    RS8 = 0xf5,
    RU8 = 0xf6,
};

// Viewport scale/offset state uses six consecutive methods per viewport
// group with a 0x20-byte stride. The raw payload is IEEE-754 float bits;
// decoding and coordinate convention handling are deliberately separate.
constexpr uint16_t kSetViewportScaleX(uint32_t index) {
    return static_cast<uint16_t>(0x0a00u + index * 32u);
}
constexpr uint16_t kSetViewportScaleY(uint32_t index) {
    return static_cast<uint16_t>(0x0a04u + index * 32u);
}
constexpr uint16_t kSetViewportScaleZ(uint32_t index) {
    return static_cast<uint16_t>(0x0a08u + index * 32u);
}
constexpr uint16_t kSetViewportOffsetX(uint32_t index) {
    return static_cast<uint16_t>(0x0a0cu + index * 32u);
}
constexpr uint16_t kSetViewportOffsetY(uint32_t index) {
    return static_cast<uint16_t>(0x0a10u + index * 32u);
}
constexpr uint16_t kSetViewportOffsetZ(uint32_t index) {
    return static_cast<uint16_t>(0x0a14u + index * 32u);
}
constexpr uint16_t kSetViewportCoordinateSwizzle(uint32_t index) {
    return static_cast<uint16_t>(0x0a18u + index * 32u);
}
constexpr uint16_t kSetViewportClipHorizontal(uint32_t index) {
    return static_cast<uint16_t>(0x0c00u + index * 16u);
}
constexpr uint16_t kSetViewportClipVertical(uint32_t index) {
    return static_cast<uint16_t>(0x0c04u + index * 16u);
}
constexpr uint16_t kSetViewportClipMinZ(uint32_t index) {
    return static_cast<uint16_t>(0x0c08u + index * 16u);
}
constexpr uint16_t kSetViewportClipMaxZ(uint32_t index) {
    return static_cast<uint16_t>(0x0c0cu + index * 16u);
}
constexpr uint16_t kSetWindowClipHorizontal(uint32_t index) {
    return static_cast<uint16_t>(0x0d00u + index * 8u);
}
constexpr uint16_t kSetWindowClipVertical(uint32_t index) {
    return static_cast<uint16_t>(0x0d04u + index * 8u);
}
constexpr uint16_t kSetViewportZClip = 0x0d7c;
constexpr uint16_t kSetViewportPixel = 0x1924;
constexpr uint16_t kSetViewportScaleOffset = 0x192c;
constexpr uint16_t kSetViewportClipControl = 0x193c;

constexpr uint32_t kViewportClipHorizontalX0Mask = 0x0000ffffu;
constexpr uint32_t kViewportClipHorizontalWidthMask = 0xffff0000u;
constexpr uint32_t kViewportClipVerticalY0Mask = 0x0000ffffu;
constexpr uint32_t kViewportClipVerticalHeightMask = 0xffff0000u;
constexpr uint32_t kWindowClipXMinMask = 0x0000ffffu;
constexpr uint32_t kWindowClipXMaxMask = 0xffff0000u;
constexpr uint32_t kWindowClipYMinMask = 0x0000ffffu;
constexpr uint32_t kWindowClipYMaxMask = 0xffff0000u;

} // namespace peanuts::maxwell::render_state
