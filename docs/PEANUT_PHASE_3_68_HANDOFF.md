# Peanut Atmosphere — Phase 3.68 handoff

Updated: 2026-12-23

## Base and scope

- Target branch: `android/accelerated-integration-staging`
- Phase 3.68 branch: `rust/phase-3.68-guest-nvdrv-hipc`
- Base: `b1e5dd8576fc32bf4c4154e67f274e42b18ab595`
- PR #399's `/dev/nvhost-gpu` GPFIFO2 ingestion is already merged in the base.
- PR #398's process-owned NvDrv work passed its own CI but is still open against an obsolete base. Phase 3.68 ports the useful parts forward rather than merging its stale branch.

## Implementation

- Move the single `NvDrvManager` into the process-owned `GuestIpcRuntime`. Android session FFI and guest HIPC now share the same FD/object namespace.
- Add a short-lived `ProcessNvDrvMemoryApi` adapter over the exact guest process, GPU-VA map and Maxwell command-state owner.
- Thread the adapter's GPU map/Maxwell state to SVC 0x21 dispatch so GPFIFO2 submissions use the process-owned command decoder.
- Add bounded HIPC A/B mapped send/receive descriptor parsing; static X input pointers remain supported for device Open and ordinary Ioctl.
- Add `sm::GetService("nvdrv")` and CMIF commands Open (0), Ioctl (1), Close (2) and Ioctl2 (11).
- Return `NotSupported` for transfer-memory Initialize, Ioctl3, unimplemented commands and unsupported device paths.
- Teardown NvDrv resources in dependency order: nvhost-as-gpu -> nvhost-gpu -> NvMap descriptors -> remaining NvMap object references -> guest address space.
- Keep descriptor and staging buffers bounded (Ioctl <=64 B, GPFIFO2 inline input <=8192 B, and existing GPFIFO entry/word limits).

## Known boundaries

- GPFIFO2 packet validation and Maxwell FIFO_DMA decoding are CPU-side only. The current backend still returns `NvResultCode::NotSupported` for GPFIFO2 after successful decode because there is no complete Vulkan graphics queue, fence/syncpoint and render-target execution path yet.
- HIPC receive-list output descriptors, exchange buffers, domain input objects, transfer-memory handles, NvDrv Initialize, Ioctl3 and other device ioctl families remain unsupported and fail closed.
- XCI/HFS0 authentication and full retail title launch remain separate dependencies.
- No A059 physical gameplay or sustained-thermal claim is made by hosted CI.

## Device policy

- Nothing Phone 3a A059 / Snapdragon 7s Gen 3 / Adreno 810 / Android 17 API 37 / arm64-v8a.
- Keep the existing 4 GiB guest-memory hard ceiling and bounded transient GPFIFO staging. No guest-memory ceiling increase.
- Preserve native display resolution and game-native frame cadence; do not add frame generation or FPS unlocking.
- Do not turn GPFIFO decode success into a fabricated GPU-success response.

## Validation gate

Require the exact-head Rust host regression, production library, host static library, shader compiler, ARM64 core cross-build, NativeActivity and complete APK packaging/manifest checks before merge. A physical A059 device run remains a separate manual stage.
