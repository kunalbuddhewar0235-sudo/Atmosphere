# Rust-native migration handoff

Updated: 2026-12-19

## Repository and branch
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Current feature branch: `rust/phase-2.50-rust-npdm-authentication`
- Integration target: `android/accelerated-integration-staging`
- Never use `master`.
- Device target: Nothing Phone 3a (A059), Snapdragon 7s Gen 3 / Adreno 810, Android 17/API 37, arm64-v8a.
- Performance targets: native panel resolution, each title's native frame cadence, no upscaling/downscaling to manufacture performance, no frame generation and no forced 90/120 FPS. These remain goals until measured on device.
- Guest memory target remains a conservative 4 GiB logical and backing ceiling.

## User's non-negotiable architecture requirement
The project target is **100% Rust: no C++ implementation and no C++ compatibility adapters retained in the finished application**. Do not add C++ code, FFI bridges to new Rust modules, C++ loader wrappers, JNI C++ adapters, or more native implementation files. Replace existing native subsystems with Rust-owned implementations and remove the old implementation once its replacement is integrated and tested.

Important current truth: the repository still contains extensive legacy C++ and a Kotlin/Java Android shell in the older application. They have not yet been removed or replaced, and therefore the whole project is not yet 100% Rust. Recent phases added and connected Rust-native package, NCA and title metadata functionality; they do not claim the full app conversion or produce the old APK.

## Latest integrated Rust milestones
All following PRs were squash-merged into `android/accelerated-integration-staging` after successful Rust-core and Android ARM64 static-library validation:

| Phase | PR | Merge commit | Rust tests |
|---|---:|---|---:|
| 2.43 — verified NCA/PFS0 to NSO guest loader | #187 | `8c1de871800fe64da461ae5c95b2236cac0a5ce5` | 177 |
| 2.44 — safe CNMT parsing and trailing SHA-256 verification from verified NCA/PFS0 | #188 | `84666b88e6c96f45e4e98923b95d122ee2937e60` | 181 |
| 2.45 — verified CNMT to package NCA metadata reconciliation | #189 | `55c29dbab01def50e4d5277046c188f9a1ad1539` | 185 |
| 2.46 — stream full NCA content SHA-256 against CNMT content hashes | #190 | `71b643f9b62a9797614b156015cf62f4695f5a97` | 189 |
| 2.47 — hash-matched NCA header, key parsing and verified PartitionFS opening | #191 | `1aadc5bbd4dbc334f2eae0cec39dccb057119ecc` | 194 |
| 2.48 — Rights-ID title-key mapping for AES-CTR NCA content | #192 | `238a98bad889d29b282bdcab3e4b70cb6e43a079` | 200 |
| 2.49 — end-to-end Program NCA to ExeFS main NSO guest mapping | #193 | `ee849c43540818b2bae336afe1b31f79c67bd4f7` | 205 |

### Completed implementation details
- The Phase 2.43 NSO loader accepts an internally integrity-checked NCA filesystem data view, finds a bounded PFS0 entry, parses NSO and transactionally maps it into Rust guest memory. A fixture bug was corrected: the NCA filesystem master hash is written at header bytes `0x08..0x28`, not `0x00..0x20`.
- Phase 2.44 added safe, owned Rust CNMT parsing and trailing-digest verification. CNMT metadata is exposed through a `VerifiedCnmt` type that production callers cannot fabricate.
- Phase 2.45 matches CNMT content IDs and declared sizes against canonical lowercase `.nca` filenames in PFS0 and returns bounded entry views without copying large NCA payloads.
- Phase 2.46 streams every byte of a referenced NCA through the incremental SHA-256 implementation using a reusable 256 KiB buffer (hard maximum 1 MiB). It rejects hash mismatches and sources that change while being read. A hash match proves consistency with the CNMT record only; it does not authenticate the NCA/CNMT signatures or decrypt content.

## Current phase
Phase 2.49 joins the verified components into one program-loading path:
1. Select the unique Program content record from the digest-verified CNMT using the caller's program id_offset.
2. Confirm the package catalog's index, size and expected hash exactly match that CNMT record.
3. Stream and verify the complete program NCA against its CNMT SHA-256.
4. Open the selected NCA PartitionFS with unencrypted, key-area AES-CTR or explicitly supplied Rights-ID title-key support.
5. Verify the NCA filesystem integrity tree and confirm the decrypted NCA header describes Program content.
6. Parse the inner ExeFS PFS0, locate the canonical ExeFS main entry (NSO image) and map it into Rust guest memory using the existing transactional NSO loader.

This is an executable-module loading path only. It does not yet parse NPDM/MOD0, apply relocations/imports, initialize TLS or process arguments, create Horizon processes/services, or verify NCA/ticket signatures.

## Validation pipeline
`.github/workflows/android-build.yml` runs the Rust-core validation pipeline:
- Host `cargo test` for Rust core unit and integration tests.
- Host Rust static-library build.
- Android ARM64 `cargo ndk` static-library cross-build.
- Verification that the ARM64 Rust artifact exists and is a valid archive.

This is not a full Android APK build or on-device emulator test. Do not run full device tests until the full application is complete and the user is ready for final integrated validation.

## Remaining full Rust replacement batches
1. Complete the NCA trust chain: implement NCA/ticket signature verification against trusted public-key material; parse ticket content and derive titlekeks from supported user-provided key material; validate the provenance of title keys; harden content decryption and format coverage.
2. Complete title loading: NPDM/MOD0 validation, NSO relocation/imports, TLS, guest process and service startup.
3. Complete the AArch64 CPU core: integer/data-processing, branch/exception, load/store, SIMD/FP, system registers, architecturally accurate exclusive monitors, MMU/faults, deterministic scheduler and instruction-level regressions.
4. Complete Horizon HLE: SVC dispatch, handles, synchronization, IPC/HIPC/TIPC, service sessions and process/thread lifecycle.
5. Port Tegra GPU virtual memory, Maxwell command decoding, NVN state and graphics IR into Rust.
6. Implement and integrate the Vulkan renderer/orchestration in Rust, tuned for Adreno 810 without changing a title's native resolution or frame cadence.
7. Replace audio, controller/input, storage, lifecycle, telemetry and UI with Rust-owned code. Prefer a Rust Android native-activity stack; no Kotlin/Java UI in the finished architecture.
8. Delete legacy C++ sources, JNI C++ entrypoints and CMake integration only after their Rust replacements are connected and the Rust-only app is buildable and tested.

## Safety and claims
- Use lawful homebrew fixtures and user-provided content/keys only.
- Do not distribute proprietary firmware, keys or commercial ROMs.
- Cargo tests and Rust static-library builds do not demonstrate commercial game compatibility.
- Do not claim native-resolution/native-FPS gameplay, thermal behavior, memory headroom or full compatibility without actual device evidence.
- For a new chat, first inspect this handoff, active PR/head commit and newest workflow run before editing.
