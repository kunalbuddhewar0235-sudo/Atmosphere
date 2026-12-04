# Phase 0.51B — Verified vertex and index state investigation

## Scope and status

This phase audits the existing Peanuts Maxwell B vertex/index state model against public Switch Maxwell B definitions and deko3d command generation. It records verified facts, current mismatches, and the evidence needed before code changes. It does not yet change the renderer or claim complete vertex/index fetch correctness.

Gate A remains on PR #26 and is preserved unchanged. This investigation is stacked on PR #26.

## Primary sources

- Maxwell B register definitions: https://github.com/devkitPro/deko3d/blob/master/source/maxwell/engine_3d.def
- Vertex buffer and attribute command generation: https://github.com/devkitPro/deko3d/blob/master/source/maxwell/gpu_3d_vbo.cpp
- Public API limits and state structures: https://github.com/devkitPro/deko3d/blob/master/include/deko3d.h
- Maxwell draw MME sequences: https://github.com/devkitPro/deko3d/blob/master/source/maxwell/draw.mme

deko3d is a public Switch homebrew reverse-engineering reference. It is strong evidence for the documented Maxwell B methods and the command sequences emitted by deko3d, but it is not proof that every official NVN path uses identical sequences. Captured title/NVN streams remain necessary before declaring complete compatibility.

## Verified register and API facts

The register definition uses method indices; Peanuts' decoder/state uses byte offsets. Convert method index to byte offset by multiplying by four.

| Resource | Method index | Byte offset | Public definition |
|---|---:|---:|---|
| Vertex attribute state | 0x458, 32 entries | 0x1160, stride 4 | BufferId bits 0–4; IsFixed bit 6; Offset bits 7–20; Size bits 21–26; Type bits 27–29; IsBgra bit 31 |
| Vertex array config | 0x700, 16 entries, stride 4 methods | 0x1C00, stride 0x10 bytes | Stride bits 0–11; Enable bit 12 |
| Vertex array start | 0x701, IOVA (two words) | 0x1C04 and 0x1C08 | Start IOVA |
| Vertex array divisor | 0x703, 16 entries | 0x1C0C + 0x10 per array | Divisor |
| Per-instance array flag | 0x620, 16 entries | 0x1880 + 4 per array | IsVertexArrayPerInstance |
| Vertex array limit | 0x7C0, 16 IOVAs, two words each | 0x1F00 + 8 per array | VertexArrayLimit |
| Index array start | 0x5F2, IOVA | 0x17C8 | IndexArrayStartIova |
| Index array limit | 0x5F4, IOVA | 0x17D0 | IndexArrayLimitIova |
| Index array format | 0x5F6 | 0x17D8 | U8=0, U16=1, U32=2 |
| Draw elements first/count | 0x5F7 / 0x5F8 | 0x17DC / 0x17E0 | First index and count trigger |

The public deko3d API defines:
- `DK_MAX_VERTEX_ATTRIBS = 32`
- `DK_MAX_VERTEX_BUFFERS = 16`
- `DkVtxAttribState::bufferId` is a 5-bit field.
- `DkVtxBufferState` contains `stride` and `divisor`.
- `DkVtxAttribSize` includes specific 32-bit, 16-bit, 8-bit and packed 10:10:10:2 / 11:11:10 encodings.
- `DkVtxAttribType`: None=0, Snorm=1, Unorm=2, Sint=3, Uint=4, Uscaled=5, Sscaled=6, Float=7.

The deko3d implementation of `dkCmdBufBindVtxBufferState` emits, for each of 16 buffer slots:
1. VertexArray Config with Enable and Stride.
2. IsVertexArrayPerInstance set to `divisor != 0`.
3. VertexArray Divisor only when divisor is nonzero.
It disables remaining slots after the supplied count.

The implementation of `dkCmdBufBindVtxBuffers` emits a VertexArray Start IOVA and a VertexArrayLimit IOVA. For a zero-sized buffer it uses a safe dummy start/limit pair; otherwise the limit is `addr + size - 1`. This is direct deko3d command-generation evidence for the vertex-array state relationship.

## Concrete findings in Peanuts' current implementation

### Finding B1 — the second vertex-stream bank is not defined by this reference

Current Peanuts constants:
- `kStreamA = 0x1C00` (method 0x700): correct base for the 16 VertexArray entries.
- `kStreamB = 0x1D00` (method 0x740): not a second bank in the public definition. The defined array ends after 16 entries, at method 0x73F.
- `kStreamInstanceA = 0x1880` (method 0x620): correct base for the 16 per-instance flags.
- `kStreamInstanceB = 0x18C0` (method 0x630): not a second bank in the public definition. The defined array ends at method 0x62F.

The B-bank state is therefore unsupported by the cited register definition and must not be treated as a second set of hardware vertex arrays. Quarantine/remove its decoding after dependent code and tests have been migrated.

### Finding B2 — attribute entries 16–31 are the second half of one 32-entry attribute array

Peanuts' `kVertexAttributeA = 0x1160` and `kVertexAttributeB = 0x11A0` are contiguous halves of the single 32-entry `VertexAttribState` array at method 0x458. The B base is entry 16, not a second hardware attribute bank paired with a second vertex-buffer bank.

The current validator iterates two banks and looks up attributes and streams using the same bank selector. This pairs attributes 16–31 with the unsupported `streamsB` array. The verified model has one 32-entry attribute array and one 16-entry vertex-buffer array. Attribute-to-buffer binding must use the attribute's BufferId and validate it against the actual 16 supported vertex-buffer slots. The 5-bit field width does not prove that IDs 16–31 are valid hardware buffer slots; deko3d's public API limit is 16.

### Finding B3 — divisor and per-instance flag are separate but related pieces of state

The current state model has `frequency` and `instanced` fields. Public evidence names the method as VertexArray Divisor, not a generic frequency, and deko3d emits IsVertexArrayPerInstance as `divisor != 0`, then emits the divisor value when nonzero.

The implementation should preserve the raw divisor and per-instance flag distinctly. It must not infer a complete instance fetch range from a boolean alone.

### Finding B4 — vertex-array limit is currently absent from Peanuts' vertex-stream state

The public method definition includes `VertexArrayLimit[16]`, and deko3d emits it when binding each vertex buffer. Peanuts currently tracks a start address, stride, enable and divisor, but does not retain the per-array limit IOVA. Current address validation uses the GPU address-space mapping rather than the guest VertexArrayLimit. These are different bounds and must both be represented/checked once the exact IOVA encoding and limit convention are validated.

### Finding B5 — instance draw parameters are not carried into the draw record

The public MME draw macros fetch instance count and base instance, loop over instances, and use `VertexBeginGlInstanceNext` between repeated draws. The indexed macro also fetches a base-vertex value. Current Peanuts `DrawCommand` stores only indexed, first, count, topology, index element width and the instance-next flag. It does not preserve instance count, base instance or base vertex.

Consequently, the current validator deliberately refuses to claim per-instance stream range validation. That conservative behavior must remain until these draw parameters and their exact method semantics are decoded and tested. Indexed vertex-fetch bounds must also account for base vertex once verified.

### Finding B6 — index format enum is supported, but address-pair and limit semantics need capture validation

The current implementation maps U8/U16/U32 format values 0/1/2, consistent with the public definition. It currently assembles start and limit from two method writes and retains a conservative strict boundary. Do not change the word ordering, address mask, alignment, or inclusive/exclusive limit interpretation without validating the IOVA encoding and captured command streams. The public deko3d VBO source provides the VertexArray start/limit emission path; it is not by itself a complete specification of all index-buffer edge cases.

## Required Gate B implementation sequence

1. Replace the two-bank stream representation with one 16-slot vertex-array state model. Preserve the 32 attribute entries as one array.
2. Remove/quarantine methods at 0x740 and 0x630; add tests proving they are not decoded as a second bank.
3. Rename `frequency` to `divisor` and model the per-instance flag independently, preserving the raw register value.
4. Add the 16 VertexArrayLimit IOVA state slots and decode their method range only after confirming the two-word IOVA ordering from the writer/trace path.
5. Validate BufferId against the 16 supported vertex-array slots; do not assume the 5-bit storage width means 32 buffers.
6. Extend DrawCommand only after method-level evidence is established for instance count, base instance, and base vertex. Until then, continue to report per-instance fetch validation as unsupported.
7. Add tests for all 16 array slots, the last array boundary, all 32 attribute entries, BufferId boundary behavior, divisor zero/nonzero, limit IOVA, and rejection of unsupported second-bank offsets.
8. Run the complete native C++ regression suite, Android unit tests/lint, and ARM64 APK build. Gate B is not complete until all pass.

## Non-claims

This investigation does not establish all official NVN vertex input behavior, all attribute size/type encodings, every index IOVA edge case, base-vertex/base-instance semantics for all draw paths, or correct rendering of commercial titles. No Vulkan vertex input translation changes are authorized by this document alone.


## Implementation update — 2026-12-04

The first corrective implementation is now committed on this PR branch:

- Replaced the two 16-slot stream banks with one 16-slot `vertexArrays` state array.
- Replaced two 16-entry attribute banks with one 32-entry attribute array.
- Changed attribute state to retain `bufferId` and resolve it against the single vertex-array namespace.
- Removed decoding of the unsupported former stream-B and per-instance-B ranges.
- Renamed generic frequency state to `divisor` and retained the per-instance flag separately.
- Added 16 VertexArrayLimit IOVA slots. The public deko3d writer emits IovaHigh followed by IovaLow; the helper defines those as the upper and lower 32-bit words. Its vertex-buffer binding path writes `addr + size - 1`, establishing an inclusive vertex-array limit for that API path.
- Extended vertex-fetch validation to require a known per-instance flag, reject unsupported instance-rate fetch validation, and enforce the guest VertexArrayLimit in addition to the GPU mapping range.
- Updated the Vulkan input description builder to use the single 32-attribute / 16-buffer model. No Vulkan renderer commands or pipeline creation were changed.
- Added regression coverage for array slot 15, attribute slot 31, full-width IOVAs, the inclusive limit, and rejection of the old unsupported B-bank offsets.

## Remaining Gate B limitations

- Instance count, base instance, and base vertex remain unimplemented in DrawCommand. Instance-rate fetches remain intentionally unvalidated and cannot be marked ready for Vulkan.
- Index-buffer LIMIT_ADDRESS semantics remain conservative and separate from the now-evidenced VertexArrayLimit semantics.
- Attribute size/type mapping is still partial. Packed formats and unsupported numeric combinations must remain unsupported rather than being silently coerced.
- Captured official NVN/title command streams are still needed to establish compatibility beyond deko3d's documented API path.

## CI status

The GitHub Actions workflows are configured for pushes and pull requests targeting `android/**`, but no workflow run is currently associated with the latest API-authored commit. Do not treat the implementation as CI-validated until both workflows have completed successfully on this head commit.


CI regression follow-up: 64-bit IOVA low-word updates must preserve the complete upper 32 bits (`0xffffffff00000000`), for both vertex-array and index-buffer address/limit state. The native regression fixture exercises a nonzero upper word to catch truncation.
