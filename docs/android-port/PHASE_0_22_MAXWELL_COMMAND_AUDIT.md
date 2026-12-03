# Phase 0.22 — Maxwell command execution foundation

## Baseline and scope

Base: Phase 0.21 commit `87ca62caaef4fd2ebad1fc45c693bb2412673e24`.

This phase adds only command-state decoding that is supported by the Maxwell B (class 0xB197) class header. It does not claim that decoded guest commands have been submitted to Vulkan.

## Correct interpretation of the on-device dispatch diagnostic

The Phase 0.21 JNI dispatch smoke test constructs six synthetic writes at methods 0x0100, 0x0200, 0x0300 and 0x0400 and registers two arbitrary diagnostic labels (0x0100 and 0x0200). Therefore, two matches and four unmatched writes are expected fixture behavior. This count is not a measurement of missing Maxwell B handlers. The UI now labels this test as a synthetic routing self-test and states that four writes are intentionally unmatched.

## Source-backed B197 method additions

The NVIDIA open-gpu-doc generated class header `classes/3d/clb197.h` defines:
- `DRAW_INDEX_BUFFER32_BEGIN_END_INSTANCE_FIRST` at 0x17e4
- `DRAW_INDEX_BUFFER16_BEGIN_END_INSTANCE_FIRST` at 0x17e8
- `DRAW_INDEX_BUFFER8_BEGIN_END_INSTANCE_FIRST` at 0x17ec
- `DRAW_INDEX_BUFFER32_BEGIN_END_INSTANCE_SUBSEQUENT` at 0x17f0
- `DRAW_INDEX_BUFFER16_BEGIN_END_INSTANCE_SUBSEQUENT` at 0x17f4
- `DRAW_INDEX_BUFFER8_BEGIN_END_INSTANCE_SUBSEQUENT` at 0x17f8

Each method uses the documented FIRST/COUNT/TOPOLOGY fields at bits 15:0, 27:16 and 31:28 respectively. The header also defines the index-size encodings at 0x17d8 as one, two and four bytes.

Phase 0.22 adds decoding for all three SUBSEQUENT indexed-draw methods, checks that the method's element width agrees with the configured index size, applies the existing conservative index-buffer range check, and marks the command as an instance-subsequent event in the model. Native regression coverage exercises all three element widths.

The B vertex-stream format path now also sets `formatValid`, matching the A-bank path.

## Explicitly unresolved / not implemented

- `DRAW_INDEX_BUFFER` at 0x17e0 has a distinct 32-bit COUNT field. It is intentionally not decoded as one of the topology-packed 0x17e4–0x17f8 draw methods.
- `SET_INDEX_BUFFER_F` at 0x17dc is retained as state, but its interaction with draw offsets is not yet applied to address calculations.
- Inclusive/exclusive semantics of the index LIMIT_ADDRESS are not established here; the existing strict conservative bound remains.
- Full instance count/base-instance semantics and instance-rate vertex fetch bounds are not wired to Vulkan.
- The B197 class header is an external hardware-method reference, not evidence extracted from the user's firmware report. The firmware report does not by itself establish these Maxwell method definitions.
- No Vulkan guest draw submission, guest shader translation, hardware Tegra GMMU, Horizon services, or game execution is implemented by this phase.

## Validation

The Phase 0.22 workflow runs the existing native C++ regression suite, Android unit tests, lint, ARM64 APK build, APK integrity checks and artifact upload. Device validation is required after CI succeeds.
