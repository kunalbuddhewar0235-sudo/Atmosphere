# Maxwell draw-state reconstruction — Phase 0.17

## Evidence boundary

Switchbrew's Switch GPU documentation describes a vertex submission observation:
- VERTEX_ARRAY_FETCH includes a stride field and enabled bit.
- VERTEX_ARRAY_START_HIGH/LOW identify the vertex-data GPU virtual address.
- VERTEX_ARRAY_LIMIT_HIGH/LOW identify the inclusive final byte address.
- VERTEX_ATTRIB_FORMAT entries select vertex attributes.
- VERTEX_BEGIN_GL, VERTEX_BUFFER_FIRST, VERTEX_BUFFER_COUNT and VERTEX_END_GL participate in the observed draw sequence.

The GPU Classes page identifies class 0xB197 as MAXWELL_B. The implementation below consumes the existing typed state model for this class.

Sources:
- https://switchbrew.org/wiki/GPU
- https://switchbrew.org/wiki/GPU_Classes

## Implemented

- Builds diagnostic snapshots for decoded draw events on a selected subchannel.
- Checks that at least one active vertex attribute exists and that every referenced attribute points to a configured, enabled stream with a nonzero stride and complete address.
- Resolves each referenced vertex stream's starting GPU VA to confirm that it is mapped.
- For indexed draws, validates the entire declared inclusive index-buffer address range against the Phase 0.15 address-space map.
- Retains draw topology, first/count fields, index element width, attribute format fields and stream metadata as decoded state; it does not reinterpret undocumented fields.
- Reports incomplete bindings and unmapped ranges rather than creating Vulkan commands.

## Deliberate limitations

- Does not calculate exact vertex fetch extents: attribute component widths/format decoding, base-vertex semantics, per-instance fetch semantics and hardware stride/frequency behavior are not sufficiently established in this layer.
- Does not calculate the exact index subrange from draw first/count semantics; it validates the declared index-buffer extent instead.
- Does not infer vertex-array LIMIT from another register or synthesize missing bounds.
- Does not translate Maxwell state into Vulkan pipelines or issue draw calls.
- Does not implement physical GMMU page tables, PTE permissions, GPFIFO submission or guest execution.

This is a conservative diagnostic reconstruction boundary, not an executable draw engine. Existing Vulkan rendering, Phase 0.14 guest memory, Phase 0.15 VA metadata and Phase 0.16 range validation are preserved.

## Tests

Host-native tests exercise a fully mapped non-indexed draw snapshot, missing vertex bindings and subchannel selection.
