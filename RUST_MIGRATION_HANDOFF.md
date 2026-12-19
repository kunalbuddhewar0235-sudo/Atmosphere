# Rust-native migration handoff

Updated: 2026-12-19

## Repository and branch
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Current feature branch: `rust/phase-2.54-mod0-dynamic-relocation-metadata`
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
| 2.50 — bounded NPDM parsing and retail ACID RSA-PSS authentication | #194 | `fce37096986a026018ca094141e6087ac209c714` | 212 |
| 2.51 — load and bind authenticated NPDM from verified ExeFS | — | `49e47b8a2d23bc031d7bca790ce9f52d2636cef5` | 216 |
| 2.52 — production NCA header Sign1 authentication | #199 | `014843ab2ac8d0ce0c3825f39228436910ff408c` | 239 |
| 2.52 — signed-ACID FAC/SAC policy and service authorization | #208 | `c71aed8a16020aeed2c95083c9f62fd5abe34937` | 244 |
| 2.53 — production Sign1-required Program NSO/NPDM loading | #205 | `811f2bc4bbeb51eb6e0e9fc2ccc95087d7d7926e` | 241 (PR); 246 on combined staging |

### Completed implementation details
- The Phase 2.43 NSO loader accepts an internally integrity-checked NCA filesystem data view, finds a bounded PFS0 entry, parses NSO and transactionally maps it into Rust guest memory. A fixture bug was corrected: the NCA filesystem master hash is written at header bytes `0x08..0x28`, not `0x00..0x20`.
- Phase 2.44 added safe, owned Rust CNMT parsing and trailing-digest verification. CNMT metadata is exposed through a `VerifiedCnmt` type that production callers cannot fabricate.
- Phase 2.45 matches CNMT content IDs and declared sizes against canonical lowercase `.nca` filenames in PFS0 and returns bounded entry views without copying large NCA payloads.
- Phase 2.46 streams every byte of a referenced NCA through the incremental SHA-256 implementation using a reusable 256 KiB buffer (hard maximum 1 MiB). It rejects hash mismatches and sources that change while being read. A hash match proves consistency with the CNMT record only; it does not authenticate the NCA/CNMT signatures or decrypt content.
- Phase 2.47 added zeroizing Rust-owned key wrappers, decrypted NCA header parsing, supported PartitionFS section opening, and scoped integrity-verified data reads. It does not verify NCA RSA Sign1 authenticity.
- Phase 2.48 added explicit user-supplied Rights-ID title-key resolution for AES-CTR content. Ticket parsing, ticket signature verification and titlekek derivation remain incomplete.
- Phase 2.49 connects the CNMT-selected Program record through package identity checks and NCA content hashing to ExeFS `main`, NSO hash validation and transactional guest-memory mapping with W^X permissions.
- Phase 2.50 ports bounded META/ACI0/ACID parsing, KernelFlags validation, thread-affinity extraction and retail ACID RSA-2048/PSS/SHA-256 authentication using fixed-width Rust arithmetic. The opaque `AuthenticatedNpdmMetadata` cannot be caller-fabricated. This authenticates ACID metadata and constrains ACI0; it does not authenticate the containing NCA or ticket.
- Phase 2.51 reads bounded `main.npdm` from the same verified ExeFS as the program NSO, authenticates ACID against the retail roots, binds ACI0 program ID to the decrypted program-NCA header, then transactionally maps NSO and returns authenticated NPDM metadata. It did not authenticate the containing NCA Sign1 or Sign2.
- Phase 2.52 ports the production NCA header Sign1 verifier to Rust, using the two generation-indexed RSA-2048/PSS/SHA-256 production moduli. The strict `with_authenticated_nca_filesystem` APIs require Sign1 before section data is exposed. Host CI passed 239 Rust tests and the Android ARM64 static-library checks. The test-only valid NCA layout vector uses a separate test key; no real production-signed NCA sample is yet in the test corpus. Sign2, ticket authentication and CNMT/title-key provenance remain incomplete.
- Phase 2.52/2.53 completes the Rust NPDM KAC validator and the signed-ACID FAC/SAC policy path. The loader intersects process filesystem access with signed ACID restrictions, checks requested services against the signed SAC rules, validates region extents inside the signed ACID payload, and fails closed for unsupported owner-list semantics. KAC and FAC/SAC are separate signed policy layers; neither by itself creates kernel objects or service sessions.
- Phase 2.53 routes both Program NSO loading and the authenticated-NPDM path through production NCA header Sign1 before exposing ExeFS bytes. Unsigned synthetic NCAs are rejected before NPDM parsing or guest memory mapping. The old `*_from_verified_title` entry points remain explicitly integrity-only diagnostic paths. PR #205 passed 241 tests on its head; combined staging after FAC/SAC merge passed 246 tests.

## Current phase
Phase 2.54 adds bounded MOD0 and ELF64 dynamic metadata parsing after NSO mapping:
1. The NSO loader reports a checked image-relative span covering the highest mapped segment and BSS end; the span is a validation limit, not a claim that all gaps are mapped.
2. The existing NSO archive parser discovers MOD0 from the text prefix. The new `mod0` module then cross-checks that discovery against MOD0 bytes read from guest memory and validates BSS, EH-frame and module-object extents against the image span.
3. The bounded ELF64 dynamic parser requires a DT_NULL terminator within 4,096 entries, caps DT_NEEDED entries and name scans, validates DT_STRTAB/DT_STRSZ, DT_SYMTAB/DT_SYMENT, RELA and RELR layout, and exposes checked relocation records.
4. AArch64 ABS64, GLOB_DAT, JUMP_SLOT and RELATIVE relocation records are decoded and validated. RELA and RELR tables are limited to one million records. The parser does not apply relocations or resolve imported symbols.
5. The ExeFS loader offers `load_nso_entry_with_dynamic_metadata_from_verified_nca_pfs0`; if dynamic metadata validation fails after mapping, it rolls back every mapping created for that NSO.

The new lower-level dynamic-metadata loader currently accepts a section-integrity-verified source. The follow-up must call it from the Sign1-authenticated filesystem callback in the retail Program title loader; do not route retail launches through integrity-only APIs.

Phase 2.53 production program loading uses `load_program_nso_from_authenticated_title` or `load_program_nso_with_authenticated_npdm_from_authenticated_title`, which require NCA Sign1 before exposing ExeFS. The old `*_from_verified_title` helpers remain integrity-only diagnostics. NCA Sign2, ticket signatures, CNMT provenance and title-key provenance are still incomplete.

Remaining program-process work includes wiring dynamic metadata into the Sign1-authenticated title path, applying relocations, resolving imports/PLT/GOT, TLS, arguments, process creation, service startup, and Horizon scheduling.


## Validation pipeline
`.github/workflows/android-build.yml` runs the Rust-core validation pipeline:
- Host `cargo test` for Rust core unit and integration tests.
- Host Rust static-library build.
- Android ARM64 `cargo ndk` static-library cross-build.
- Verification that the ARM64 Rust artifact exists and is a valid archive.

This is not a full Android APK build or on-device emulator test. Do not run full device tests until the full application is complete and the user is ready for final integrated validation.

## Remaining full Rust replacement batches
1. Complete the NCA trust chain: implement NCA/ticket signature verification against trusted public-key material; parse ticket content and derive titlekeks from supported user-provided key material; validate the provenance of title keys; harden content decryption and format coverage.
2. Complete title loading: remaining FAC/SAC/KAC capability semantics, MOD0 validation, NSO relocation/imports, TLS, process arguments, guest process and service startup.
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
