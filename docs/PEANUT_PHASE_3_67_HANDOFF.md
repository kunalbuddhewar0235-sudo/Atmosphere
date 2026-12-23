# Peanut Atmosphere — Phase 3.67 handoff

Updated: 2026-12-23

## Branch and base

- Target: `android/accelerated-integration-staging` at `6dd061e0192f88a05132f4a32d800c7081f4ab2b`.
- Feature branch: `rust/phase-3.67-process-owned-nvdrv`.
- Phase 3.66's process-owned Maxwell FIFO_DMA decoder is already merged in PR #397.
- Stale PR #395 remains open but is non-mergeable against current staging; do not merge it as-is. Its CI passed on its old head. PR #396's PFS0/HFS0/plain-NCA forwarding work is already merged.

## Phase 3.67 scope

- Give each authenticated title its own `NvDrvManager`, FD namespace, NvMap object table and nvhost-as-gpu AS state.
- Expose bounded title-scoped open/ioctl/close methods through `AuthenticatedTitleRuntime`.
- Teardown closes nvhost-as-gpu first so mapped buffers, reservations and VA regions are retired before NvMap allocations are freed.
- `NvDrvManager::close_all` consumes every NvMap reference and unregisters remaining allocation generations before the coordinator releases the guest address space.
- Add a deterministic host regression proving per-title FD/object isolation and title-release cleanup.

## Explicit boundary

- This phase connects the already implemented NvMap/nvhost-as-gpu ioctl backend to the authenticated title lifetime. It does **not** add the missing `nvdrv` HIPC service, file-descriptor descriptors, `/dev/nvhost-channel`, GPFIFO submit ioctl, syncpoint/fence ABI or a real guest command-stream ingress.
- The existing Maxwell command processor is still reached through a host-side authenticated-runtime API, not through guest NVDRV submissions.
- Unsupported ioctl families continue to fail closed. Do not invent layouts for missing channel ioctls.

## Target device and memory policy

- Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a.
- Keep the 4 GiB guest RAM hard ceiling; descriptor ownership does not justify enlarging it.
- Keep storage reads bounded for UFS 2.2. No measured loading-speed claim is made without physical-device benchmarking.
- No resolution downscaling, frame generation or FPS unlocking; preserve native game cadence when eventually rendering.

## Validation and next phase

- Exact-head Rust host regression, production core, host static library, shader compiler, ARM64 core, NativeActivity and APK packaging checks must all pass before merge.
- No physical A059 gameplay or sustained thermal test is implied by CI.
- Next: implement a bounded guest-visible `nvdrv` HIPC/CMIF endpoint with per-session device handles, descriptor/IPC buffer validation and transactional close semantics. Only after that, add the researched Switch `nvhost-channel`/GPFIFO submission ABI and feed validated pushbuffer words into the process-owned Maxwell command processor.
