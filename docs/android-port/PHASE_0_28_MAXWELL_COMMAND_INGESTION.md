# Phase 0.28 — bounded Maxwell command-stream ingestion

## Baseline

Base commit: `457334f8f7e9feaf2cc122ef1e0a0480bf346ec8` (0.27.1 device-validated branch).

## Scope

This phase adds a bounded ingestion boundary from the existing metadata-level guest GPU address-space model into the existing Maxwell pushbuffer decoder:

1. Validate the complete command-list GPU VA range against one current mapping.
2. Read bytes from the matching handle-backed guest allocation.
3. Convert little-endian 32-bit command words without host-endian assumptions.
4. Apply the existing packet decoder with explicit word and write limits.
5. Feed the decoded result into the existing Maxwell B197 state model.

The new path does not infer Tegra hardware page-table formats, PTE permissions, NVDRV ioctl behavior, or automatic GPU VA placement. It does not claim to ingest live Switch command buffers. The regression fixture is synthetic data stored in the same bounded guest-allocation model.

## Correctness and safety

- Empty, oversized, unmapped, cross-mapping, and truncated command lists are rejected.
- Byte-count multiplication is checked before allocation.
- The existing decoder remains the single source of packet parsing behavior.
- Maxwell B197 state application remains transactional and is not coupled to Vulkan submission.
- Command ingestion is a prerequisite to command execution, not proof of GPU execution.

## Deferred

- Hardware Tegra GMMU page tables and verified page-walk semantics.
- Live NVDRV/NVHOST address-space and command submission.
- Complete Maxwell method coverage, object binding and synchronization semantics.
- Guest shader translation, Vulkan pipeline creation from guest shaders, and game execution.

## Validation

The host-native regression test maps a synthetic allocation, ingests its command words through the GPU VA resolver, decodes two B197 method writes, applies them to Maxwell state, and verifies rejection of out-of-range, malformed, and over-limit command lists. Android CI also builds the ARM64 APK.
