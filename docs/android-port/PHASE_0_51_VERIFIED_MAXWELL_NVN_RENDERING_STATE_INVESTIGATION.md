# Phase 0.51 — Verified Maxwell/NVN rendering-state investigation

## Status and scope

This is an evidence and implementation-audit phase. It does not implement render targets, viewport/scissor translation, GPU timestamps, dynamic resolution, or a frame scheduler. The goal is to establish method semantics and identify unsafe assumptions before those systems are connected.

Phase 0.50 remains a guest/host presentation contract only. PR #23 is intentionally left open and unmerged.

## Evidence standard

The primary public reference used here is devkitPro/deko3d's Maxwell B (0xB197) engine definition and implementation. deko3d describes itself as a Switch homebrew low-level graphics API and as the product of reverse engineering centered on the official NVN library. This makes it valuable hardware evidence, but not proof that every official NVN path emits identical command sequences. Any production mapping must still be cross-checked against captured Switch/NVN command streams and known-good behavior.

References:
- https://github.com/devkitPro/deko3d
- https://github.com/devkitPro/deko3d/blob/master/source/maxwell/engine_3d.def
- https://github.com/devkitPro/deko3d/blob/master/source/dk_variable.cpp
- https://github.com/devkitPro/deko3d/blob/master/include/deko3d.h
- https://github.com/devkitPro/deko3d/blob/master/Primer.md
- yuzu Maxwell3D register structure and history: https://ni.4a.si/anonymous/yuzu/tree/src/video_core/engines/maxwell_3d.h?id=0e9a17b029d54f7d08a3c50156af96ca048ce367

The register definition expresses method indices in 32-bit words. Peanuts' current decoder/state code expresses method offsets in bytes. Convert by multiplying the reference method index by four before comparing with the project's constants.

## Verified method families from the public Switch Maxwell B definition

| State family | Method-index range / entry | Byte offset in current project convention | Evidence in deko3d |
|---|---:|---:|---|
| Color render targets | 0x200, 8 entries with 0x10-word stride | 0x800 base | Address, horizontal/vertical extent, format, tile mode, array mode, layer stride and base layer are defined |
| Viewport transform | 0x280, 16 entries with 8-word stride | 0xA00 base | Scale, translate, swizzle and subpixel precision bias |
| Viewport | 0x300, 16 entries with 4-word stride | 0xC00 base | Horizontal, vertical and depth range |
| Scissor | 0x380, 16 entries with 4-word stride | 0xE00 base | Enable, horizontal and vertical bounds |
| Depth target | 0x3F8 onward | 0xFE0 base | Address, format, tile mode, layer stride, plus separate horizontal/vertical extent and enable methods |
| Vertex attribute state | 0x458, 32 entries | 0x1160 base | Buffer ID, fixed/active bit, offset, size, type and BGRA flag |
| Vertex arrays | 0x700, 16 entries with 4-word stride | 0x1C00 base | Config/stride/enable, IOVA start and divisor |
| Per-instance vertex-array flags | 0x620, 16 entries | 0x1880 base | One per-instance flag per array |
| Index array | 0x5F2 start, 0x5F4 limit, 0x5F6 format | 0x17C8, 0x17D0, 0x17D8 | Start/limit IOVAs and U8/U16/U32 format |
| Indexed draw | 0x5F7 first, 0x5F8 count | 0x17DC, 0x17E0 | First and count methods; count is separately named as a draw-triggering method |
| Non-indexed draw | 0x35D first, 0x35E count | 0xD74, 0xD78 | Separate first/count methods |
| Vertex begin/end | 0x586 begin, 0x585 end | 0x1618, 0x1614 | Primitive and instance flags are defined on begin |

This table records public reference definitions, not an assertion that the existing implementation already decodes these states correctly.

## Concrete discrepancies in the current implementation

### 1. Non-indexed draw methods

Current constants in `maxwell_b_state.cpp`:
- `kDrawArraysFirst = 0x1214` → method index 0x485
- `kDrawArraysSubsequent = 0x1218` → method index 0x486

The deko3d definition names method 0x485 as `TiledCacheUnkConfig`; it does not define it as DrawArraysFirst. It defines `DrawArraysFirst` at 0x35D and `DrawArraysCount` at 0x35E. The current names/decoding therefore must not be treated as verified draw semantics.

### 2. Indexed draw methods

Current constants for indexed draw events span byte offsets 0x17E4–0x17F8, corresponding to method indices 0x5F9–0x5FE. The public definition instead identifies:
- 0x5F7: `DrawElementsFirst`
- 0x5F8: `DrawElementsCount`

The current `kDrawIndexCount = 0x17E0` correctly lands on method 0x5F8, but the code currently leaves it unhandled. The custom 32/16/8-bit first/subsequent methods at 0x5F9–0x5FE are not established by the cited definition. Do not use these as an implementation contract.

### 3. Second vertex-stream bank

Current code declares `kStreamB = 0x1D00` (method index 0x740) and `kStreamInstanceB = 0x18C0` (method index 0x630). The cited definition describes 16 vertex arrays at 0x700 and 16 per-instance flags at 0x620. It does not establish a second 16-entry bank at 0x740/0x630. Keep this path unsupported until independent evidence establishes it.

The 32-entry vertex-attribute definition at 0x458 is distinct from the vertex-array definition. A second attribute range is therefore not evidence of a second vertex-buffer array.

### 4. Index limit boundary

The current code deliberately uses a conservative end-before-limit check and comments that inclusive/exclusive semantics remain unsettled. Preserve that uncertainty. Do not relax the boundary or reinterpret the limit until the IOVA method encoding and captured draw behavior establish the exact range contract.

## Gate A correction: draw method sequence

The initial implementation treated draw parameters as packed values on invented method offsets. Gate A replaces that model with the sequence demonstrated by deko3d's MME draw macros:

- Non-indexed: `DrawArraysFirst` (method 0x35D) sets first vertex; `VertexBeginGl` (0x586) carries primitive and instance flags; `DrawArraysCount` (0x35E) supplies the vertex count and triggers the draw; `VertexEndGl` (0x585) closes the sequence.
- Indexed: `DrawElementsFirst` (0x5F7) sets first index; `VertexBeginGl` carries primitive and instance flags; `DrawElementsCount` (0x5F8) supplies index count and triggers the draw; `VertexEndGl` closes the sequence.
- Index-array state is separate: start (0x5F2), limit (0x5F4), and format (0x5F6). Format values are U8=0, U16=1, U32=2.

In Peanuts' byte-addressed method convention, multiply each method index by four. Therefore the draw methods are 0xD74, 0xD78, 0x17DC and 0x17E0 respectively. Primitive is taken from the low 16 bits of `VertexBeginGl`, and the instance-next flag is bit 26. A count write is not a packed topology/first/count word.

The implementation retains the existing conservative index-limit boundary because the exact inclusive/exclusive interpretation remains unresolved. It does not claim complete indexed base-vertex/base-instance handling. The tests cover the observed method sequence and reject the old guessed draw offsets rather than silently treating them as draws.

Primary implementation evidence:
- https://github.com/devkitPro/deko3d/blob/master/source/maxwell/draw.mme
- https://github.com/devkitPro/deko3d/blob/master/source/maxwell/engine_3d.def

## Render-target, viewport and scissor investigation plan

1. Implement read-only method capture for the method families listed above, preserving raw method index, subchannel, value, ordering and source pushbuffer identity.
2. Capture multiple real Switch workloads and correlate method writes with NVN render-target bind/update calls where available.
3. Resolve the address-pair/IOVA encoding, dimensions, format values, tiling, array/layer fields and depth-target enable behavior independently.
4. Resolve viewport transform separately from viewport bounds. Preserve floating-point bit patterns; do not normalize, clamp or flip coordinates before the guest convention is established.
5. Resolve scissor enable and bounds separately, including multi-viewport behavior and the relationship to screen scissor.
6. Only then add a guest render-target snapshot model and a Vulkan translation mapping. Keep guest image extent/format/layout separate from Android swapchain extent/format.

## Timestamp semantics

The deko3d implementation distinguishes two timestamp positions:
- `DkCounter_TimestampPipelineTop` is emitted through a GPFIFO semaphore release at the pipeline top.
- `DkCounter_Timestamp` is emitted through the Maxwell 3D report-semaphore counter path using the Crop unit.

The public API converts timestamp ticks using `dkTimestampToNs(ts) = (ts * 625) / 384`. The current GPU tick can also be queried directly through `nvGpuGetTimestamp` in `dkDeviceGetCurrentTimestamp`.

These are distinct observation points. Do not substitute Android frame timestamps, CPU wall-clock time, fence completion time, or display refresh count for guest GPU timestamps. Capture the exact report method, pipeline position, unit and conversion used by the guest before mapping it to Vulkan timestamp queries. Validate wraparound and monotonicity with real captures.

## Dynamic resolution and frame scheduling

The static register definitions establish render-target and viewport state but do not, by themselves, establish the title's dynamic-resolution policy or the guest frame scheduler.

Required evidence:
- time-ordered render-target extent/format changes during representative workloads;
- associated NVN calls or game-side mode changes, where observable;
- guest timestamp/query history and the decision points that consume it;
- presentation interval and actual present events;
- docked/handheld profile transitions, without assuming a resolution from the profile name.

Keep the Phase 0.50 guest cadence contract independent from host display refresh. A future scheduler must preserve guest cadence and use explicit guest timing/present evidence; 120 Hz host capability must not be interpreted as permission to unlock guest FPS.

## Implementation gates

- Gate A: Correct or disable the unsupported draw-method mappings identified above; add tests against the public method definitions and raw captured command streams.
- Gate B: Confirm vertex-array count and per-instance mapping; quarantine the unverified second bank.
- Gate C: Capture and validate render-target, viewport and scissor state without translating it yet.
- Gate D: Validate guest timestamp report semantics and conversion.
- Gate E: Establish dynamic-resolution transitions and guest present cadence.
- Gate F: Only after A–E, implement render-target allocation/recreation and guest-to-host scheduling.

## Explicit non-claims

This investigation does not claim official NVN source access, complete Maxwell register coverage, correct game rendering, native resolution/FPS execution, or a working Switch emulator. It establishes a traceable evidence baseline and records specific code paths that must not be trusted yet.
