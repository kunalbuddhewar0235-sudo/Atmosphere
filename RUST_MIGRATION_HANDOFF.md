# Rust migration handoff

Updated: 2026-12-19

## Repository contract
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Current feature branch: `rust/phase-2.32-pfs0-metadata-parser-v1`
- Never work on `master`.
- Target device: Nothing Phone 3a (A059), Snapdragon 7s Gen 3 / Adreno 810, Android 17/API 37, arm64-v8a.
- Performance targets remain native panel resolution and each title's native frame cadence; no forced 90/120 FPS, no frame generation, no resolution downscaling. These remain targets, not proven game-performance claims.
- Keep guest/app memory conservative (about 4 GiB ceiling) for Android LMKD safety.

## Current phase: consolidated package-container validation in Rust
PR: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/174

The phase has been widened into one package-to-executable-loading boundary: container metadata parsing plus a static ARM64 ELF load-plan validator.

Rust-owned validation modules in this branch:
- `pfs0.rs`: PFS0 header/table/name/range validation, duplicate names and overlapping data ranges.
- `hfs0.rs`: HFS0 header/table/name/range validation, hashed-size bounds, hash metadata extraction, duplicate names and overlapping data ranges.
- `xci.rs`: XCI CardHeader magic/size, page-based root HFS0 offset conversion, root header bounds, canonical root partition names/count.
- `elf_loader.rs`: static ELF64/AArch64 ET_EXEC validation, program-header bounds, PT_LOAD permissions/ranges/alignment, overlap rejection, entry-point validation, and memory-budget planning.
- Existing earlier Rust migrations remain: CNMT digest, NCA section integrity, NCA main-header metadata, `prod.keys`/key-area key parsing, memory/resource/submission/runtime policies.

C++ remains a narrow compatibility adapter for bounded file reads, source stability, entry streaming, and applying the validated ELF map plan to the existing guest address-space mapper. HFS0/XCI SHA-256 streaming still uses the existing libvapours crypto backend; it has not yet been migrated to Rust. Vulkan, Maxwell/Tegra runtime, Horizon/Atmosphère and Dynarmic integration are not yet fully migrated.

## CI and merge gate
- CI workflow #1914 was queued for the package-container integration commit before this handoff update. Because committing this file changes the PR head, check the newest run on the current branch head rather than treating #1914 as validation for the handoff commit.
- Host Rust tests, Rust static-library build, Dynarmic tests, shader compilation, host-native regression suite, Android unit tests/lint and ARM64 APK build must all pass before merge.
- Earlier failures were distinct:
  1. Rust CNMT/NCA SHA-256 backend undefined reference in native test links.
  2. Duplicate SHA-256 implementation objects in the XCI regression link.
  3. XCI/PFS0 Rust FFI unresolved symbol in host-native test linking.
- Workflow now asserts Rust PFS0/HFS0/XCI/ELF ABI symbols using `nm`; XCI static libraries are linked in a linker group to resolve cyclic archive references.
- Do not merge PR #174 until every required job/check is green. After merge, verify staging CI before the next feature.

## Next large Rust consolidation batches
1. Finish/verify this package and static ELF loader batch; merge only after full CI passes.
2. Expand the executable pipeline in a grouped Rust migration: NSO/NRO parsing, ExeFS metadata/section loading, module dependency resolution, and title manifest/CNMT-to-executable wiring.
3. Consolidate guest ARM64 process/runtime orchestration, virtual memory policy, SVC dispatch contracts and scheduler policy in Rust, while retaining Dynarmic as an execution adapter until a Rust CPU core is actually integrated and tested.
4. Consolidate Maxwell/Tegra command decoding, GPU virtual-memory bookkeeping, graphics IR and Vulkan orchestration in Rust as a single graphics subsystem; keep only the minimum Vulkan/NDK ABI bridge required by Android.
5. Migrate input/audio/lifecycle/telemetry and then do the end-to-end device pass.

## Honesty/safety rules
- A successful parser or APK build does not establish working commercial Switch games.
- Use lawful homebrew fixtures and user-provided content/keys only; do not distribute proprietary firmware, keys or ROMs.
- Report exact CI evidence and actual code changes. Never imply work ran in the background unless a scheduled run confirms it.
- For new chats, inspect the current PR head, open PRs and latest CI before changing files. Do not repeat already completed work.
