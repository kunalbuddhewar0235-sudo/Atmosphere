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

## Phase 0.20 indexed vertex-fetch validation

- Guest GPU allocations can now be attached to the address-space memory handles used by TegraGpuAddressSpace; the VA resolver supplies the allocation handle and byte offset before any read.
- Allocation reads are bounded, handle-scoped, synchronized, and reject missing allocations, null destinations, empty reads, and out-of-range spans.
- Indexed draws first validate the conservative index-buffer span, then read exactly draw.count * indexElementBytes from the mapped allocation when backing bytes are available.
- 8-, 16-, and 32-bit indices are decoded explicitly as little-endian values. The minimum and maximum referenced vertex indices are recorded.
- Each active per-vertex attribute is checked across the conservative contiguous interval from minimum through maximum referenced index. This can reject a valid sparse-index draw whose holes cross an unmapped range, but it does not under-validate the referenced extrema.
- If allocation bytes are not attached, the validator reports indexedVertexValuesUnavailable and does not claim vertex-fetch safety.
- This remains a host-side diagnostic model. It does not establish full Maxwell shader input semantics, submit GPU commands, or create Vulkan pipelines.
- Stream-frequency / per-instance interpretation remains deferred. The current register field is recorded but is not assigned an instancing divisor without authoritative B197 semantics and tests.

## Phase 0.21 vertex-input and Vulkan pipeline cache integration

- Maxwell B vertex stream instance flags are decoded from SET_VERTEX_STREAM_INSTANCE_A(i) at 0x1880 + 4*i and SET_VERTEX_STREAM_INSTANCE_B(i) at 0x18C0 + 4*i. The B197 header defines bit 0 as IS_INSTANCED.
- Stream frequency values are retained as the divisor candidate. The Vulkan descriptor records the value but deliberately does not mark instanced bindings ready: instance count/first-instance fetch bounds and enabled Vulkan vertex-attribute-divisor support are not yet wired into the draw model.
- The format mapper converts a conservative subset of B197 component-layout and numeric-type combinations to backend format identities. Packed formats, R/B-swizzled formats and combinations without a verified direct mapping remain unsupported rather than silently misinterpreted.
- Pipeline compatibility fingerprints include topology, vertex formats, attribute offsets, stream strides, index mode and instance-rate metadata, but exclude GPU virtual addresses and draw counts. This permits pipeline reuse across buffer rebinds. The 64-bit fingerprint is a cache hint, not a collision-proof identity; a real cache must compare canonical state or use the driver's VkPipelineCache.
- The Vulkan backend translates supported backend formats to VkFormat, checks VK_FORMAT_FEATURE_VERTEX_BUFFER_BIT on the selected physical device, and builds VkVertexInputBindingDescription / VkVertexInputAttributeDescription arrays.
- Bank B locations/bindings are assigned indices 16..31 in the current backend mapping, matching the separate 16-entry B method bank. This mapping must still be checked against translated guest shader input locations before game draws can use it.
- A device-owned VkPipelineCache wrapper now creates VkGraphicsPipeline objects from caller-supplied shader stages, layout and render pass while injecting the validated vertex-input state. Access to the VkPipelineCache is mutex-protected; cache data can be exported for persistence by a longer-lived renderer.
- The existing offscreen triangle diagnostic now creates its pipeline through this wrapper and supplies a synthetic R32G32B32 vertex-input binding/attribute. Its built-in shader uses gl_VertexIndex and does not fetch that synthetic attribute; this verifies VkFormat feature support, VkVertexInput state construction and real vkCreateGraphicsPipelines integration on device, but it is not a translated Switch draw.
- The current diagnostic creates and destroys its VkPipelineCache with the probe device. Persistent cache reuse across renderer sessions is an integration task for the long-lived renderer context, not yet a measured performance gain.
- Instance-rate draws, guest shader interface matching, packed-format conversion, Maxwell primitive emulation, and actual guest GPU command submission remain unsupported.

## Next evidence required

1. Confirm method ordering and multiword address semantics against real, legally obtained command traces or additional primary documentation.
2. Verify stream/attribute array bounds and the exact interpretation of the index limit and first-index fields.
3. Add vertex/index buffer memory mapping only after guest GPU virtual address translation and bounds rules are independently implemented.
4. Add Vulkan draw translation only after shader, descriptor, synchronization, and resource semantics are covered by correctness tests.


## Phase 0.24 guest-to-Vulkan buffer bridge

- Added `vulkan_guest_buffer_bridge` as a shared Vulkan resource helper for creating host-visible, host-coherent vertex/index buffers from a bounded guest-allocation snapshot.
- The bridge validates its host-side arguments, creates the Vulkan buffer, selects a compatible memory type, allocates/binds memory, maps once, copies the supplied bytes, and unmaps before command recording.
- The indexed-draw diagnostic now uses this bridge for both the guest-derived vertex and index snapshots before binding them to `vkCmdDrawIndexed`.
- Resource ownership remains explicit: the renderer retains the Vulkan buffer and memory handles and destroys them only after the submitted work is idle.
- This phase still stages bytes through CPU snapshots; it is not zero-copy, does not alias guest memory into Vulkan, and does not implement Tegra hardware GMMU translation or cache-coherency semantics. The bridge consumes bytes that have already been resolved/read by the existing validated guest-memory path.
- The fixture remains synthetic. A passing on-device diagnostic proves that the fixture's Maxwell-derived vertex/index data can be uploaded and consumed by a Vulkan indexed draw; it does not prove arbitrary game draw streams, shader compatibility, or Switch game execution.
