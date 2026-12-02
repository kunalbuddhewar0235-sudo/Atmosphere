# Tegra GPU buffer validation — Phase 0.16

## Evidence basis

Switchbrew's Switch GPU documentation states that GPU-address-space mappings are used for textures, command lists/push buffers, vertex/index buffers, and shaders. It describes GPFIFO entries as pointers to FIFO command lists composed of 32-bit command and argument words. Its vertex-data observation documents VERTEX_ARRAY_START_HIGH/LOW and VERTEX_ARRAY_LIMIT_HIGH/LOW as the GPU virtual start address and that address plus vertex-data size minus one.

References:
- https://switchbrew.org/wiki/GPU
- https://switchbrew.org/wiki/GPU_Classes

## Implemented

- Vertex ranges are checked using inclusive start/limit addresses.
- Index ranges are checked using an explicit byte span supplied by the caller; index element formats and count decoding are not guessed.
- Command-list spans are checked using a caller-supplied count of 32-bit words.
- Alignment is checked only where explicitly supplied by the caller or documented for the 32-bit command stream.
- Every accepted span must resolve wholly inside one mapped GPU VA range through the Phase 0.15 address-space model.
- Overflow, empty ranges, misalignment, reversed vertex limits, and unmapped/out-of-bounds spans are rejected with diagnostic error strings.

## Not implemented / not claimed

- Maxwell register decoding for vertex/index state, index element type decoding, primitive assembly, shader fetch semantics, or GPU command execution.
- GPFIFO ioctl submission, physical GMMU page tables, PTE permissions, physical memory translation, Vulkan buffer import, or draw submission.
- Automatic guesses for vertex stride, attribute extent, index type, or hardware alignment requirements.

This phase is a validation boundary for future command decoding, not a renderer or emulator execution path. Phase 0.14 guest memory, Phase 0.15 address-space metadata, and the existing Vulkan renderer remain unchanged.

## Tests

Host-native tests cover inclusive vertex limits, alignment rejection, reversed limits, mapping bounds, index byte spans, 32-bit command-list word sizing, empty command lists, and integer overflow.
