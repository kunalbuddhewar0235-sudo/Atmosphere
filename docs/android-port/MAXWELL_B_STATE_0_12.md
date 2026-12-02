# Maxwell B (0xB197) typed state reconstruction — Phase 0.12

## Scope and safety boundary

This module reconstructs a deliberately limited subset of Maxwell B 3D class state from decoded method writes. It does not access Tegra hardware, read game memory, execute GPU commands, create Vulkan resources, or claim game compatibility. It records validated draw descriptions only; GPU submission remains disabled.

The class ID and method offsets below are taken from NVIDIA's public `open-gpu-doc/classes/3d/clb197.h` header. NVIDIA's class overview identifies Maxwell B / `clb197.h` as applying to GM200/GM204/GM206 and T210. T210 is the Tegra X1 family relevant to the Switch, but this does not prove every Switch firmware stream uses only this class or these methods.

Sources:
- NVIDIA class overview: https://github.com/NVIDIA/open-gpu-doc/blob/master/classes/3d/README.txt
- NVIDIA Maxwell B header: https://github.com/NVIDIA/open-gpu-doc/blob/master/classes/3d/clb197.h
- Mesa hardware-doc overview of command method headers: https://docs.mesa3d.org/drivers/nvk/hardware_docs.html

The NVIDIA header carries its own permissive license and copyright notice. This project does not copy the full generated header; it records a small set of method offsets and field definitions with source attribution.

## Implemented class/method subset

All offsets are byte offsets in the Maxwell B class header; pushbuffer decoder output already expresses methods as byte offsets.

| Method | Offset | Reconstructed data |
|---|---:|---|
| SET_OBJECT | 0x0000 | class ID per subchannel |
| SET_VERTEX_ATTRIBUTE_A(i) | 0x1160 + 4*i | stream, active flag, byte offset, component format, numeric type, R/B swap |
| SET_VERTEX_ATTRIBUTE_B(i) | 0x11A0 + 4*i | same fields for B bank |
| DRAW_VERTEX_ARRAY_BEGIN_END_INSTANCE_FIRST | 0x1214 | first vertex, count, topology |
| DRAW_VERTEX_ARRAY_BEGIN_END_INSTANCE_SUBSEQUENT | 0x1218 | first vertex, count, topology |
| SET_INDEX_BUFFER_A..F | 0x17C8..0x17DC | 40-bit base/limit address pairs, element size, first value |
| DRAW_INDEX_BUFFER32/16/8_BEGIN_END_INSTANCE_FIRST | 0x17E4/0x17E8/0x17EC | indexed draw parameters and index width |
| SET_VERTEX_STREAM_A_FORMAT/LOCATION_A/LOCATION_B/FREQUENCY | 0x1C00 + 16*i | stride, enable, 40-bit address, frequency |
| SET_VERTEX_STREAM_B_FORMAT/LOCATION_A/LOCATION_B/FREQUENCY | 0x1D00 + 16*i | same fields for B bank |

The stream and attribute arrays are bounded to the 16 entries represented by the documented method ranges in this subset. Unknown methods remain unhandled.

## State and validation behavior

- Object class is tracked independently for each of the eight pushbuffer subchannels.
- Typed Maxwell B methods are interpreted only after that subchannel is bound to class `0xB197`.
- Buffer addresses are marked valid only after both upper and lower address words have arrived.
- Index element-size values 0, 1, and 2 map to 8-, 16-, and 32-bit indices; value 3 is rejected.
- Draw records require a nonzero count and a topology value in the documented 0..14 range.
- Indexed draws require complete base/limit/element-size state and matching draw/index element widths.
- Indexed draw byte ranges are checked against the declared index-buffer limit before a draw record is accepted. Because the class header names the limit field but does not establish inclusive/exclusive runtime semantics, the current validator uses a deliberately strict rule: the draw's exclusive end must be strictly below the declared limit. This may reject a boundary-valid draw, but avoids assuming the final byte is accessible. Revisit only when runtime evidence establishes the convention.
- Address arithmetic overflow is rejected.
- A failed batch is atomic: the state object is not partially updated.
- The limit address is retained but its inclusive/exclusive interpretation is not assumed in this phase. No memory access or index fetch is performed.
- No method is sent to Vulkan. The draw list is diagnostic state only.

## Phase 0.19 vertex-fetch validation

- Non-indexed draws now calculate each active attribute's complete fetch span from the first vertex, draw count, stream stride, attribute byte offset, and supported component width.
- Checked multiply/add operations reject address and size overflow before GPU-VA resolution.
- The complete fetch span must resolve inside one mapped GPU address-space range; validating only the stream base is no longer sufficient.
- Attribute width, numeric type, and offset-within-stride are checked before a fetch is considered valid.
- Indexed draws validate only the conservative common index-buffer range `[base, limit)` because the available class-header evidence does not establish whether `LIMIT_ADDRESS` is inclusive. The final boundary byte may therefore be conservatively excluded. Index-buffer base alignment is checked against the selected index width. Indexed vertex-fetch bounds remain explicitly unresolved because the current memory/address-space model does not yet expose readable guest index bytes, so the maximum referenced vertex cannot safely be inferred.
- These checks remain diagnostics only. They do not read index data, create Vulkan pipelines, or submit GPU commands.

## Next evidence required

1. Confirm method ordering and multiword address semantics against real, legally obtained command traces or additional primary documentation.
2. Verify stream/attribute array bounds and the exact interpretation of the index limit and first-index fields.
3. Add vertex/index buffer memory mapping only after guest GPU virtual address translation and bounds rules are independently implemented.
4. Add Vulkan draw translation only after shader, descriptor, synchronization, and resource semantics are covered by correctness tests.
