# Verified Rust migration checkpoint — 2026-12-20

This file supplements the historical migration log. It is the authoritative current-run checkpoint; older entries in RUST_MIGRATION_HANDOFF.md contain historical snapshots and must not be read as current branch state.

## Repository state
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD: `2e7e0271498bdf94f7eaf529526e4726cca86ee9`
- Latest merged implementation PR: #251 (Phase 2.71).
- Post-merge staging workflow: #50523886555, completed successfully. Rust guest runtime validation and migration readiness jobs passed.
- Documentation PR: #252, branch `docs/phase-2.71-staging-checkpoint-correction`, targeting staging.
- PR #252 workflow #50530073681 completed successfully: Rust host tests, host static library, Android ARM64 cross-build and archive verification all passed; migration readiness report passed.
- PR #252 remains open in the latest repository query. Do not report it merged until GitHub confirms the merge.

## Phase 2.71 security boundary
The signed ES TicketBody_v2 is exactly 0x180 bytes. The RSA signature envelope is separate. Appended ticket sections are outside that signature and remain untrusted until separately validated. PR #251 merged this correction.

## CPU implementation status
`rust/peanuts-graphics-core/src/a64_cpu.rs` contains a bounded AArch64 interpreter foundation, not a complete Switch CPU or JIT. It currently implements selected integer, branch, memory and exclusive operations. SIMD/FP execution, complete system-register/exception behavior, MMU integration, full architectural coverage and performance validation remain outstanding. The existing tests include deterministic synthetic instruction fixtures; they do not establish commercial-game compatibility.

## Architecture and evidence boundaries
The desired finished application is Rust-only. The repository still contains legacy C++ and Kotlin/Java application code; full migration is incomplete. Rust static-library cross-compilation is not an APK/device validation. No new Nothing Phone 3a measurements are recorded by this checkpoint.

Target constraints remain Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a, conservative 4 GiB guest-memory ceiling, native resolution and each title's native frame cadence. These are requirements, not measured performance claims.

## Next phase
After PR #252 is merged and staging CI is verified, begin a single source-audited AArch64 SIMD/FP instruction increment with deterministic host tests. Keep unsupported encodings fail-closed. Do not start a second overlapping CPU implementation. Subsequent dependencies include system-register/exception handling, MMU, guest process startup, Horizon SVC/IPC and the Maxwell/NVN-to-Vulkan path.

The complete Deep Research report identified by session 6b261ef0-ff1c-83ee-8c5e-dd737627f6ca was not independently verified as available during this run; implementation assumptions remain repository-evidence-based.
