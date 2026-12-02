# Phase 0.18 — Vulkan draw-pipeline preparation

## Evidence and register interpretation

The target class is Maxwell B (class ID 0xB197). Mesa's Maxwell-B class header documents:
- Draw topology values 0..14 for array and indexed draw methods.
- Vertex attribute fields: stream bits 0..4, source bit 6, byte offset bits 7..20, component-width format bits 21..26, numeric type bits 27..29, R/B swap bit 31.
- Vertex stream format: stride bits 0..11 and enable bit 12.
- Stream address upper bits in LOCATION_A and lower bits in LOCATION_B.
- Numeric type values 1..7: SNORM, UNORM, SINT, UINT, USCALED, SSCALED, FLOAT. Value 0 is marked deprecated/unused.
Sources: Mesa Nouveau NVB197 class definitions (https://fossies.org/linux/mesa/src/nouveau/headers/nvidia/classes/clb197.h) and Switchbrew GPU observations (https://switchbrew.org/wiki/GPU).

## Implemented

- Backend-neutral input-state description, with Vulkan core topology numeric values represented without depending on Vulkan headers.
- Maps Maxwell topology values 0, 1, 3, 4, 5 and 6 to Vulkan point-list, line-list, line-strip, triangle-list, triangle-strip and triangle-fan.
- Explicitly rejects line-loop (2), quads/quad-strip/polygon (7..9), adjacency (10..13) and patch (14) for this phase; no implicit topology lowering.
- Validates known component-width codes against a byte-width table, numeric type range 1..7, attribute offset plus byte width within stream stride, enabled stream, mapped start address, and consistent binding descriptions.
- Produces pipeline input descriptions only. No VkPipeline creation or vkCmdDraw call is made.

## Limitations

- The byte-width table reflects named component-width formats in the Maxwell-B register definitions; exact VkFormat selection/conversion and shader interface matching remain future work.
- Does not calculate full vertex fetch extents, index data values, primitive restart, base vertex, instance divisors/frequency, or attribute bank A/B execution semantics beyond preserving their source bank.
- Does not translate quad/polygon/adjacency/patch topologies.
- Does not submit GPU work, implement hardware GMMU translation, or run Switch games.
- Existing Vulkan renderer remains untouched.

## Tests

Host-native tests verify topology mappings/rejections, format-width decoding, attribute offset/stride validation, mapped binding generation and rejection of unsupported topology.
