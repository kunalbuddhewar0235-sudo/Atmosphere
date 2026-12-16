#include "maxwell_render_state_capture.h"

#include <cassert>
#include <cstdint>
#include <iostream>

using namespace peanuts::maxwell;

static MethodWrite write(uint8_t subchannel, uint16_t method, uint32_t value) {
    MethodWrite result{};
    result.subchannel = subchannel;
    result.method = method;
    result.value = value;
    return result;
}

int main() {
    static_assert(render_method::colorTargetAddressUpper(0) == 0x0800);
    static_assert(render_method::colorTargetLayerOffset(7) == 0x09e0);
    static_assert(render_method::viewportScaleX(15) == 0x0be0);
    static_assert(render_method::viewportClipMaxZ(15) == 0x0cfc);
    static_assert(render_method::windowClipVertical(7) == 0x0d3c);
    static_assert(render_method::scissorVertical(15) == 0x0ef8);

    MaxwellRenderStateCapture capture;
    DecodeResult decoded{};
    decoded.ok = true;
    decoded.writes = {
        write(0, 0x0000, kRenderCaptureMaxwellBClassId),
        write(0, render_method::colorTargetAddressUpper(0), 0x000000ab),
        write(0, render_method::colorTargetAddressLower(0), 0x12345678),
        write(0, render_method::colorTargetWidth(0), 1920),
        write(0, render_method::colorTargetHeight(0), 1080),
        write(0, render_method::colorTargetFormat(0), 0x000000cf),
        write(0, render_method::colorTargetMemoryLayout(0), 0x01020304),
        write(0, render_method::colorTargetThirdDimension(0), 1),
        write(0, render_method::colorTargetArrayPitch(0), 0x1000),
        write(0, render_method::colorTargetLayerOffset(0), 0x2000),
        // Raw IEEE-754 bit patterns are preserved exactly, not converted.
        write(0, render_method::viewportScaleX(2), 0x3f800000),
        write(0, render_method::viewportOffsetY(2), 0xbf000000),
        write(0, render_method::viewportCoordinateSwizzle(2), 0x00010203),
        write(0, render_method::viewportSnapGridPrecision(2), 0x00000400),
        write(0, render_method::viewportClipHorizontal(3), 0x07800010),
        write(0, render_method::viewportClipVertical(3), 0x04380020),
        write(0, render_method::viewportClipMinZ(3), 0x00000000),
        write(0, render_method::viewportClipMaxZ(3), 0x3f800000),
        write(0, render_method::windowClipHorizontal(4), 0x077f0000),
        write(0, render_method::windowClipVertical(4), 0x04370000),
        write(0, render_method::scissorEnable(5), 1),
        write(0, render_method::scissorHorizontal(5), 0x077f0000),
        write(0, render_method::scissorVertical(5), 0x04370000),
        write(0, render_method::viewportZClip, 0x00000001),
        write(0, render_method::viewportPixel, 0x00000001),
        write(0, render_method::viewportScaleOffset, 0x00000001),
        write(0, render_method::viewportClipControl, 0x00000019),
        // A different object class must not be interpreted as Maxwell B197.
        write(1, 0x0000, 0x1234),
        write(1, render_method::colorTargetWidth(0), 0xdeadbeef),
        // A reserved gap in a target group is intentionally not claimed.
        write(0, 0x0824, 0xfeedface)
    };

    const auto result = capture.apply(decoded);
    assert(result.ok);
    assert(result.writes == decoded.writes.size());
    assert(result.classBindings == 2);
    assert(result.recognizedRenderWrites == 26);
    assert(capture.writeCount() == decoded.writes.size());
    assert(capture.objectClass(0) == kRenderCaptureMaxwellBClassId);
    assert(capture.objectClass(1) == 0x1234);
    const auto immutableSnapshot = capture.snapshot(0);
    assert(immutableSnapshot.colorTargets[0].width.valid);
    assert(immutableSnapshot.colorTargets[0].width.raw == 1920u);

    const auto& target = capture.colorTarget(0, 0);
    assert(target.addressUpper.valid && target.addressUpper.raw == 0xab);
    assert(target.addressLower.valid && target.addressLower.raw == 0x12345678);
    assert(target.width.valid && target.width.raw == 1920);
    assert(target.height.valid && target.height.raw == 1080);
    assert(target.format.valid && target.format.raw == 0xcf);
    assert(target.memoryLayout.valid && target.memoryLayout.raw == 0x01020304);
    assert(target.thirdDimension.valid && target.thirdDimension.raw == 1);
    assert(target.arrayPitch.valid && target.arrayPitch.raw == 0x1000);
    assert(target.layerOffset.valid && target.layerOffset.raw == 0x2000);

    const auto& transform = capture.viewportTransform(0, 2);
    assert(transform.scaleX.valid && transform.scaleX.raw == 0x3f800000);
    assert(transform.offsetY.valid && transform.offsetY.raw == 0xbf000000);
    assert(transform.coordinateSwizzle.valid &&
           transform.coordinateSwizzle.raw == 0x00010203);
    assert(transform.snapGridPrecision.valid &&
           transform.snapGridPrecision.raw == 0x00000400);

    const auto& clip = capture.viewportClip(0, 3);
    assert(clip.horizontal.valid && clip.horizontal.raw == 0x07800010);
    assert(clip.vertical.valid && clip.vertical.raw == 0x04380020);
    assert(clip.minZ.valid && clip.minZ.raw == 0);
    assert(clip.maxZ.valid && clip.maxZ.raw == 0x3f800000);

    const auto& window = capture.windowClip(0, 4);
    assert(window.horizontal.valid && window.horizontal.raw == 0x077f0000);
    assert(window.vertical.valid && window.vertical.raw == 0x04370000);

    const auto& scissor = capture.scissor(0, 5);
    assert(scissor.enable.valid && scissor.enable.raw == 1);
    assert(scissor.horizontal.valid && scissor.horizontal.raw == 0x077f0000);
    assert(scissor.vertical.valid && scissor.vertical.raw == 0x04370000);

    assert(capture.viewportZClip(0).valid && capture.viewportZClip(0).raw == 1);
    assert(capture.viewportPixel(0).valid && capture.viewportPixel(0).raw == 1);
    assert(capture.viewportScaleOffset(0).valid &&
           capture.viewportScaleOffset(0).raw == 1);
    assert(capture.viewportClipControl(0).valid &&
           capture.viewportClipControl(0).raw == 0x19);
    assert(!capture.colorTarget(1, 0).width.valid);
    assert(!capture.colorTarget(0, 1).width.valid);
    assert(!capture.windowClip(0, 8).horizontal.valid);
    assert(!capture.scissor(0, 16).enable.valid);

    // A valid prefix followed by an invalid subchannel must not publish any
    // prefix changes or advance the write counter.
    DecodeResult invalid{};
    invalid.ok = true;
    invalid.writes = {
        write(0, render_method::colorTargetWidth(0), 3840),
        write(8, render_method::colorTargetWidth(0), 2560)
    };
    const auto rejected = capture.apply(invalid);
    assert(!rejected.ok && rejected.error == "invalidRenderStateMethodWrite");
    assert(capture.colorTarget(0, 0).width.raw == 1920);
    assert(capture.writeCount() == decoded.writes.size());

    DecodeResult overLimit{};
    overLimit.ok = true;
    overLimit.writes = {write(0, render_method::colorTargetWidth(0), 1)};
    const auto limited = capture.apply(overLimit, 0);
    assert(!limited.ok && limited.error == "renderStateWriteLimitExceeded");
    assert(capture.colorTarget(0, 0).width.raw == 1920);

    DecodeResult notDecoded{};
    const auto decodeFailure = capture.apply(notDecoded);
    assert(!decodeFailure.ok && decodeFailure.error == "decodeResultNotSuccessful");

    // Later writes update only the selected raw field; reset retires all state.
    DecodeResult update{};
    update.ok = true;
    update.writes = {write(0, render_method::colorTargetWidth(0), 2560)};
    const auto updated = capture.apply(update);
    assert(updated.ok && updated.recognizedRenderWrites == 1);
    assert(capture.colorTarget(0, 0).width.raw == 2560);
    capture.clear();
    assert(capture.writeCount() == 0);
    assert(capture.objectClass(0) == 0);
    assert(!capture.colorTarget(0, 0).width.valid);

    std::cout << "Maxwell raw render-state capture tests: PASS\\n";
}
