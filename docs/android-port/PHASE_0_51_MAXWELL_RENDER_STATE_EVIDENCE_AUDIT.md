# Phase 0.51 — Maxwell render-state evidence audit

## Objective

Establish a source-backed register/method reference for the MAXWELL_B 3D
class before adding render-target, viewport, scissor, or presentation-state
decoding. This phase records method offsets and bit fields only; it does not
claim NVN-to-Vulkan rendering support.

## Evidence and applicability

Primary hardware interface source:
- NVIDIA `open-gpu-doc/classes/3d/clb197.h`
- Upstream commit: `9fdf5c4062007929d9f4e6cbad9c9771fe61b880`
- Header blob SHA: `6ba793e8f4b9db8173b1a63f656e233e5b45fd7d`
- NVIDIA class README identifies MAXWELL_B as `clb197.h` and lists `t210`
  among GPUs using this class.

This is a class-level hardware reference. It is not by itself proof that every
NVN title or every Switch firmware build emits each method in the same way.
The project's Switch 23.5.0 reverse-engineering report and saved runtime logs
are a second, title/runtime-specific evidence stream.

## Verified method groups

All offsets below are byte method addresses in the NVB197 class.

### Color render targets

For target index `j`, the header defines a 64-byte group:
- address upper: `0x0800 + 0x40*j`
- address lower: `0x0804 + 0x40*j`
- width: `0x0808 + 0x40*j`, bits 27:0
- height: `0x080c + 0x40*j`, bits 16:0
- format: `0x0810 + 0x40*j`, bits 7:0
- memory layout/block geometry: `0x0814 + 0x40*j`
- third dimension: `0x0818 + 0x40*j`
- array pitch: `0x081c + 0x40*j`
- layer offset: `0x0820 + 0x40*j`

The format enumerants are NVB197 class values, not Vulkan VkFormat values.
The header enumerates many formats; the code intentionally names a small
verified subset and does not infer byte size, compression, or Vulkan mapping.

### Viewport transform and clipping

The header defines per-viewport scale/offset/swizzle at base `0x0a00`
with a `0x20` byte stride. Horizontal/vertical viewport clip and min/max Z
use base `0x0c00` with a `0x10` byte stride. Window clip horizontal/vertical
uses base `0x0d00` with a `0x08` byte stride.

Separate global controls are present for viewport Z clip (`0x0d7c`),
pixel center (`0x1924`), scale/offset enable (`0x192c`), and clip control
(`0x193c`). The header gives field names and bit positions; interpreting
floating-point payloads, coordinate origin, depth convention, viewport
multicast, and interaction with NVN window-origin mode still requires
runtime evidence and tests.

## Cross-check against saved Switch runtime logs

Saved Luigi's Mansion 3 runtime logs show:
- NVN window crop `0,0 1280x720`.
- NVN swapchain initialization with three textures at `1920x1080`, format
  `0x38`.
- A game-configured present interval and a separate panel refresh report.
- Runtime diagnostics also report texture/view format pairs and actual target
  allocations at both `1280x720` and `1200x900`.

These observations demonstrate why game render/window dimensions, texture
allocations, and Android presentation dimensions must be tracked separately.
They do not identify the exact Maxwell method writes that produced each
target, nor prove that the log's NVN formats directly equal NVB197 formats.

## Existing implementation audit

The repository already has a partial Maxwell B state model for vertex
attributes, streams, index buffers, and draw packets. This phase deliberately
does not alter those mappings. The new constants/tests cover only the newly
audited render-target and viewport/window-clip method groups.

## Not yet verified / intentionally not implemented

- NVN texture object to Maxwell color-target method correlation.
- Depth/stencil target method mapping and layout.
- NVN-to-NVB197 color-format translation and Vulkan format feature support.
- Viewport float interpretation and Y-origin conversion.
- Scissor/window-clip enable semantics and multi-viewport count.
- Dynamic-resolution policy and when a game changes target dimensions.
- Guest GPU timestamp/report semantics and their relationship to NVN frame
  pacing or a title's own dynamic-resolution controller.
- Exact swapchain recreation and render-target lifetime rules.

## Next evidence gate

Before implementing state decoding, capture actual pushbuffer method writes
from a controlled title while changing render-target dimensions or mode, then
correlate those writes with NVN texture/window logs. Add fixtures from that
capture and compare against the pinned NVB197 header. No guessed methods,
formats, limits, or origin behavior should be promoted to executable code.
