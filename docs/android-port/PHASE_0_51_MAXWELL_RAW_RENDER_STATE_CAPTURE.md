# Phase 0.51 — raw Maxwell B197 render-state capture

## Goal and scope

Add a read-only consumer for a small set of named Maxwell B197 3D methods. The consumer preserves method payloads verbatim and makes the captured state available beside the existing draw-state parser. This is capture only: it does not create render targets, resolve texture memory, translate formats, set Vulkan dynamic state, or submit GPU work.

## Evidence source

Primary method reference: NVIDIA `open-gpu-doc/classes/3d/clb197.h`:
- https://github.com/NVIDIA/open-gpu-doc/blob/master/classes/3d/clb197.h
- NVIDIA's 3D class overview identifies `clb197.h` as MAXWELL_B and lists `t210` among the GPUs using that class:
  https://github.com/NVIDIA/open-gpu-doc/blob/master/classes/3d/README.txt

The implementation stores byte-addressed method locations. The header's values are class method offsets, not MMIO register addresses. The capture deliberately does not reinterpret the raw 32-bit payload.

## Captured method families

- Color-target group, byte base `0x0800`, stride `0x40`: address upper/lower, width, height, format, memory/layout, third dimension, array pitch and layer offset. Eight target slots are captured.
- Viewport transform group, byte base `0x0a00`, stride `0x20`: scale X/Y/Z, offset X/Y/Z, coordinate swizzle and snap-grid precision. Sixteen slots are captured.
- Viewport clip group, byte base `0x0c00`, stride `0x10`: horizontal, vertical, minimum Z and maximum Z. Sixteen slots are captured.
- Window-clip methods at `0x0d00` and `0x0d04` with an `0x08` stride are captured for the eight method pairs before the separately named clip-ID extent family begins at `0x0d40`.
- Scissor group, byte base `0x0e00`, stride `0x10`: enable, horizontal and vertical. Sixteen slots are captured.
- Global viewport controls: viewport Z clip (`0x0d7c`), pixel center (`0x1924`), scale/offset enable (`0x192c`) and clip control (`0x193c`).

The method names and offsets are copied from the NVIDIA class header. Slot counts in this implementation are conservative bounds for the named ranges and are not claims about every application/runtime use.

## Runtime integration

`MaxwellGuestCommandProcessor` passes each decoded method batch to the raw capture sidecar. Only methods in the listed families, while the subchannel is bound to class `0xB197`, are treated as recognized render-state writes. Unsupported methods continue to fail the batch. Both the existing draw state and raw render state are committed only after the command batch and draw-description validation succeed.

The capture path is fixed-size and transactional. Invalid subchannels/method addresses, oversized batches, or decode failures do not partially commit. `reset()` retires the raw capture state with the rest of the guest command processor.

## Explicitly unresolved

- Color/depth target address encoding, tiling, compression, memory layout and byte-size semantics.
- Mapping class format enumerants to NVN texture formats or Vulkan formats.
- Depth/stencil target ingestion and attachment relationships.
- Viewport float interpretation, Y-origin, depth convention and clip-control effects.
- Window clip versus scissor interaction, enable semantics and coordinate origin.
- NVN command-stream correlation for actual Switch workloads.
- Guest frame boundaries, shader translation, hardware GMMU behavior and Vulkan submission.

No coordinate normalization, format conversion, GMMU/PTE inference, or Vulkan rendering behavior is introduced by this phase.
