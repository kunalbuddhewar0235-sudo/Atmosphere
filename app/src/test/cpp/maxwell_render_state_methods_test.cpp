#include "maxwell_render_state_methods.h"
#include <cassert>
#include <cstdint>
#include <iostream>
using namespace peanuts::maxwell::render_state;

int main() {
    static_assert(kSetColorTargetA(0) == 0x0800);
    static_assert(kSetColorTargetB(0) == 0x0804);
    static_assert(kSetColorTargetWidth(0) == 0x0808);
    static_assert(kSetColorTargetHeight(0) == 0x080c);
    static_assert(kSetColorTargetFormat(0) == 0x0810);
    static_assert(kSetColorTargetMemory(0) == 0x0814);
    static_assert(kSetColorTargetThirdDimension(0) == 0x0818);
    static_assert(kSetColorTargetArrayPitch(0) == 0x081c);
    static_assert(kSetColorTargetLayer(0) == 0x0820);
    static_assert(kSetColorTargetA(1) - kSetColorTargetA(0) == 64);
    static_assert(kSetColorTargetWidth(7) == 0x09c8);
    static_assert(kColorTargetWidthMask == 0x0fffffff);
    static_assert(kColorTargetHeightMask == 0x0001ffff);
    static_assert(static_cast<uint8_t>(ColorTargetFormat::RF16_GF16_BF16_AF16) == 0xca);
    static_assert(static_cast<uint8_t>(ColorTargetFormat::A2B10G10R10) == 0xd1);
    static_assert(static_cast<uint8_t>(ColorTargetFormat::RF32) == 0xe5);

    static_assert(kSetViewportScaleX(0) == 0x0a00);
    static_assert(kSetViewportScaleY(0) == 0x0a04);
    static_assert(kSetViewportOffsetX(0) == 0x0a0c);
    static_assert(kSetViewportCoordinateSwizzle(0) == 0x0a18);
    static_assert(kSetViewportScaleX(1) - kSetViewportScaleX(0) == 32);
    static_assert(kSetViewportClipHorizontal(0) == 0x0c00);
    static_assert(kSetViewportClipVertical(0) == 0x0c04);
    static_assert(kSetViewportClipMaxZ(0) == 0x0c0c);
    static_assert(kSetViewportClipHorizontal(1) - kSetViewportClipHorizontal(0) == 16);
    static_assert(kSetWindowClipHorizontal(0) == 0x0d00);
    static_assert(kSetWindowClipVertical(0) == 0x0d04);
    static_assert(kSetViewportZClip == 0x0d7c);
    static_assert(kSetViewportPixel == 0x1924);
    static_assert(kSetViewportScaleOffset == 0x192c);
    static_assert(kSetViewportClipControl == 0x193c);

    // Method offsets are byte offsets and must be word-aligned.
    for (uint32_t i = 0; i < 8; ++i) {
        assert((kSetColorTargetFormat(i) & 3u) == 0);
        assert((kSetViewportScaleX(i) & 3u) == 0);
        assert((kSetViewportClipHorizontal(i) & 3u) == 0);
    }
    std::cout << "Maxwell render-state method reference tests: PASS\n";
}
