# Phase 0.23 — Vulkan indexed draw recording

## Baseline

Based on Phase 0.22 branch `android/maxwell-command-execution-0.22`.

## Changes

- Added `vulkan_draw_recorder`, which accepts a Maxwell-derived draw description only when the caller has already marked its topology, vertex formats, instance rate, and memory ranges validated.
- The recorder validates required Vulkan buffer handles, binding identity, index element width, index-buffer alignment, and the indexed byte span before recording.
- Records `vkCmdBindPipeline`, the required `vkCmdBindVertexBuffers` calls, `vkCmdBindIndexBuffer`, and `vkCmdDrawIndexed` for indexed descriptions; non-indexed descriptions use `vkCmdDraw`.
- 8-bit indices are rejected unless the caller explicitly indicates that the Vulkan uint8-index extension/feature is enabled.
- Pipeline creation now copies the caller's input-assembly state and overrides its topology with the validated Maxwell-derived topology. Unsupported topologies are rejected.
- The on-device offscreen diagnostic now creates a host-visible synthetic 16-bit index buffer containing indices 0, 1, 2, records an indexed triangle through the recorder, submits the command buffer, waits on its fence, and reads back the image. Its JSON reports `drawMode=vkCmdDrawIndexed`, `drawRecorded=true`, and `indexCount=3`.

## Safety and scope

- The device diagnostic uses synthetic host test data and a diagnostic shader that reads `gl_VertexIndex`. It proves that the Vulkan indexed draw command path records, submits, completes, and renders on the device; it does not prove guest Maxwell command translation.
- The recorder does not resolve guest GPU virtual addresses to Vulkan buffers. The caller must provide handles that correspond to the already validated/resolved guest allocations. No such guest-allocation-to-Vulkan-buffer bridge is yet wired into the Android app.
- `SET_INDEX_BUFFER_F` (0x17dc) is still retained as state but is not applied to index offsets. The generated class header names its field `FIRST`, but the current implementation does not assume its interaction with draw-method FIRST fields without stronger behavioral evidence.
- The Vulkan index offset passed to the recorder is a resolved Vulkan-buffer offset, separate from the draw's first-index value.
- Instance-rate streams remain rejected until draw instance-count semantics and divisor support are validated.
- No guest shader translation, Tegra hardware GMMU, Horizon services, ARM64 guest execution, game loading, or Switch game execution is implemented.

## Validation

Phase 0.23 CI compiles the new Android Vulkan code, runs the existing host-native regression suite, Android unit tests and lint, builds the ARM64 APK, verifies its native library, and uploads the debug artifact. Device validation of the indexed draw result is required after installation.
