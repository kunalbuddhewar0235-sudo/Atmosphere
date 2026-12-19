# Peanut Atmosphere development handoff

Updated: 2026-12-19 07:29 UTC

## Current checkpoint

- Target branch: `android/accelerated-integration-staging` (never develop on `master`).
- Staging HEAD: `84f0b9263ae76ee80cc685a9cdd6ab999566d447`.
- Latest integrated phase: Phase 2.31, Rust-owned NCA `prod.keys` parsing and key-area key selection.
- Merged PR: #172 (`rust/phase-2.31-prod-keys-parser-v1`).
- Merge commit: `84f0b9263ae76ee80cc685a9cdd6ab999566d447`.
- Staging workflow: [#50458586238](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/50458586238), completed successfully.
- Both workflow jobs passed: Rust host regression/static-library build, Dynarmic stress, shader generation, complete native C++ regressions, Android unit tests/lint, ARM64 rendering APK and isolated CPU smoke APK verification.
- Artifacts: `peanuts-atmosphere-rendering-debug` (3,256,263 bytes) and `peanuts-atmosphere-a64-device-smoke` (2,901,209 bytes); both unexpired at run time, expiry 2027-01-18.
- No currently open PR was found from the recent pull request listing. Several older open PRs remain; do not assume they are current or merge them without checking their diffs against staging.

## Rust migration status

Merged Rust-owned modules include CNMT parsing/catalog/patch/extended-header/digest verification and NCA section integrity, NCA main-header parsing, and prod.keys parsing/key selection. C++ remains as narrow ABI adapters and retains existing trusted cryptographic primitives where migration has not been independently proven.

## Important boundaries and blockers

- Phase 2.31 parses caller-supplied key files and selects key-area entries; it does not derive master keys, decrypt title content, resolve rights IDs, or prove game compatibility.
- NCA AES/XTS/CTR and header-signature cryptography remain security-sensitive C++/upstream-backed operations; do not replace cryptographic primitives as an incidental parser migration.
- GPU path is not end-to-end: current Rust graphics-batch module validates a bounded serialized envelope, while Maxwell command interpretation, guest address-space semantics, shader translation, Vulkan resource acquisition/recording/submission still span C++ components.
- Android device-only sustained rendering, thermal, memory-pressure and package-permission revocation checks remain distinct from host CI.
- Deep Research session 6b261ef0-ff1c-83ee-8c5e-dd737627f6ca was not available as a complete final report at this checkpoint; use repository evidence and label research-dependent assumptions.

## Target constraints

Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a; conservative 4 GiB guest-memory ceiling; no resolution downscaling, frame generation, FPS unlocking, or forced 90/120 FPS. Preserve each game's native cadence; make no performance/compatibility claims without device measurements.

## Next phase

Inspect the existing NCA header crypto implementation and its tests before selecting Phase 2.32. Prefer moving only deterministic, portable orchestration/format policy into Rust while retaining the audited AES/SHA/signature backend behind a narrow ABI. Add known-answer and malformed-input host regressions, validate C++ ABI layout, run Rust plus full native/Android CI, merge only after all checks pass, then verify staging CI. In parallel, only take independent GPU/CPU work when it does not conflict with the selected content pipeline change.
