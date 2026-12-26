# Nothing Phone 3a (A059) — VROOOM evaluation and Adreno 810 driver profile

## Decision

Use **VROOOM as an architectural reference and optional host-side software-rendering/correctness reference**, not as the production graphics driver for the Nothing Phone 3a.

VROOOM is a Rust software Vulkan ICD. Its rasterizer, ROP, texture sampling, Cranelift shader JIT, and NEON SIMD execute on the CPU. Its Android deployment documented upstream is a vendor SP-HAL installed as `/vendor/lib64/hw/vulkan.vrooom.so`, selected through `ro.hardware.vulkan=vrooom`, with AOSP/Soong and vendor SELinux integration. That is not an app-private replacement driver on stock, non-rooted Nothing OS. It would also compete with the Switch CPU emulator for the phone's A720/A520 cores rather than use Adreno 810 execution.

The production path remains **Vulkan through the Adreno 810**, using a matching Mesa Turnip/Freedreno build where the user explicitly imports one. No system Vulkan property, vendor partition, kernel module, boot image, or root-only setting is changed.

## A059 hardware target

| Component | Target |
|---|---|
| Phone model | Nothing Phone (3a), model A059 |
| SoC | Qualcomm Snapdragon 7s Gen 3, SM7635, 4 nm |
| CPU | 1× Cortex-A720 up to 2.5 GHz; 3× Cortex-A720 up to 2.4 GHz; 4× Cortex-A520 up to 1.8 GHz |
| GPU | Qualcomm Adreno 810 |
| GPU API baseline | Vulkan 1.3, OpenGL ES 3.2, OpenCL 2.0 FP |
| Display | 6.77-inch AMOLED, 1084 × 2392, adaptive refresh up to 120 Hz |
| RAM / storage | SKU-dependent RAM and storage; runtime memory budget must be determined from fresh Android samples, not the advertised SKU size |

For the emulator, keep guest Switch output at the guest's native render extent and frame cadence. The Android panel's 1084 × 2392 pixels and 120 Hz capability do not imply that a Switch title should be rendered at that panel resolution or unlocked to 120 FPS.

## VROOOM ideas that transfer safely

- Keep the graphics/runtime code in Rust and use portable AArch64 NEON paths.
- Keep shader and pipeline caches bounded, content-keyed, and safe to evict.
- Make allocation failure explicit; do not publish partially initialized GPU resources.
- Keep Vulkan synchronization, guest syncpoints, resource pins, and fence retirement distinct.
- Use device-reported Vulkan limits, formats, queue capabilities, and memory properties instead of hard-coded desktop assumptions.

Do not copy VROOOM source files into this GPL-2.0-only repository as part of this integration. This change contains an independent device-identity/profile implementation, not a VROOOM code port.

## Driver activation guard

A custom driver imported into the app is accepted for the A059 production shell only when Vulkan reports all of the following:

1. Qualcomm Vulkan vendor ID `0x5143`.
2. A physical-device name identifying Adreno 810.
3. Vulkan API 1.3 or newer.
4. Driver properties identifying Turnip/Freedreno.

A failed check rejects the custom loader and leaves the shell's existing system-driver fallback available. A VROOOM CPU software ICD, SwiftShader, a different Adreno generation, an API-1.2 driver, or a driver that does not expose Turnip identity is not silently treated as the A059 Turnip stack.

This identity check is a safety gate, not a claim that every A810 Turnip build is stable or fully conformant. Community Adreno 8xx builds are experimental and still require real A059 verification.

## Runtime policy

- Keep Turnip app-private through the existing loader integration. Do not overwrite Android's system Vulkan library or set `ro.hardware.vulkan`.
- Query capabilities from the selected physical device; enable only features actually reported by that driver.
- Keep the existing bounded Vulkan memory manager, revision-qualified guest upload cache, and fence-held resource leases.
- Keep the shader/pipeline cache bounded; invalidate entries when the driver UUID, pipeline-cache UUID, or device identity changes.
- Use a conservative one-frame-in-flight path until A059 fence and presentation measurements validate a deeper queue.
- Do not apply global CPU affinity, undocumented `TU_DEBUG` environment variables, or GPU clock/thermal controls as defaults. Measure first.

## Required A059 validation

1. Record device name, vendor/device IDs, API version, driver name/info, driver UUID, memory heaps/types, queue families, non-coherent atom size, and required format support.
2. Confirm graphics + compute + Android surface presentation on the same selected queue/device.
3. Test ASTC/ETC2 support and the exact image formats/usage combinations used by guest textures and render targets.
4. Verify upload flush, GPU completion fence, readback invalidation, and native resource retirement under sustained load.
5. Run the synthetic guest draw through NvDrv GPFIFO, Maxwell decode, Vulkan recording, queue submit, fence retirement, syncpoint completion, and presented output.
6. Repeat on physical A059 with temperature, frame-time, memory/RSS, and driver logs captured. Host CI is not proof of physical-device gameplay compatibility.

## Upstream references

- Google VROOOM: https://github.com/google/vrooom
- VROOOM Android integration: https://github.com/google/vrooom/blob/main/docs/ANDROID.md
- VROOOM design: https://github.com/google/vrooom/blob/main/docs/DESIGN.md
- Qualcomm Snapdragon 7s Gen 3: https://www.qualcomm.com/products/mobile/snapdragon/smartphones/snapdragon-7-series-mobile-platforms/snapdragon-7s-gen-3-mobile-platform
- Nothing Phone (3a) official specifications: https://nothing.tech/pages/phone-3a
- Mesa Turnip A8xx community driver packages: https://github.com/whitebelyash/AdrenoToolsDrivers/releases

The VROOOM and Mesa references are external projects. This document does not imply that Google VROOOM officially supports Adreno 810 or that community A810 Turnip builds are certified.
