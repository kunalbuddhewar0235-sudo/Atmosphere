# Peanut Atmosphere development handoff

**Updated:** 2026-12-22  
**Target:** Nothing Phone 3a (A059), Snapdragon 7s Gen 3 / Adreno 810, Android 17/API 37, ARM64  
**Integration branch:** `android/accelerated-integration-staging` (never use `master`)

## Current verified checkpoint

- **Staging HEAD:** `614b76528e8c412175576821a7f0ee1e63e869c1`.
- **Merged PR #366:** Phase 3.21 persistent Rust process and memory lifecycle; merge commit `873e4619cf0d0dc434412ab3fb6106083af69f0f`.
- **Merged PR #367:** Phase 3.22 authenticated Rust title execution orchestration; merge commit `f838ec12f6e5e57f4f01add94e92dd6df35f75d0`.
- **Merged PR #368:** Phase 3.23 Rust-owned Android NSP/XCI descriptor ingress; merge commit `614b76528e8c412175576821a7f0ee1e63e869c1`.
- **Phase 3.23 post-merge staging CI:** push workflow [#3942](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/50979810049) completed successfully on 2026-12-22. All three jobs passed: Rust guest runtime validation, ARM64 debug APK / Rust NativeActivity packaging, and Rust migration-readiness report.
- The later workflow #3943 was cancelled; it is not the successful validation record. The successful #3942 run is tied to staging HEAD `614b765`.

## Delivered integration

- Phase 3.21 provides persistent process-owned guest memory, thread lifecycle and selected process-scoped SVCs.
- Phase 3.22 provides an authenticated title-runtime coordinator. It accepts a typed `VerifiedCnmt`, reconciles the complete outer PFS0 catalog, validates the selected Program NCA and its authentication/integrity chain, loads supported NSO/MOD0 content and publishes an owned main thread. It does not yet discover and authenticate the metadata NCA automatically from a selected NSP/XCI.
- Phase 3.23 adds Rust-owned, bounded random-access NSP/PFS0 and XCI/HFS0 inspection from a duplicated Android SAF descriptor. Kotlin/JNI still supplies the descriptor and the legacy reader is used for differential agreement.
- Current Android package ingress is metadata inspection, not a full title-launch path. It does not yet perform retail XCI CardHeader RSA verification, automatic metadata-NCA discovery, NCA decryption/rights processing from the selected package, or end-to-end launch from the UI.

## Next implementation phase

**Phase 3.24 — package-to-authenticated-CNMT discovery (Rust):**

1. Add a bounded, deterministic catalog-selection layer over the Rust PFS0/XCI package readers.
2. Identify candidate meta-NCA entries only from package metadata and validated naming/content metadata; do not infer authenticity from filename.
3. Stream candidate NCA content hashes against the applicable verified package metadata before opening them.
4. Reuse the existing user-key-only NCA header, rights/title-key and section-integrity gates to open a candidate metadata NCA.
5. Load the CNMT entry through `load_verified_cnmt_from_nca_pfs0`, preserving the typed `VerifiedCnmt` gate.
6. Add synthetic host fixtures for no-meta, multiple-meta, malformed, hash-mismatch, encrypted-without-key, rights-ID mismatch and successful authenticated metadata paths.
7. Keep this phase independent of UI and do not alter user-owned ROMs, keys or firmware. No proprietary key or firmware material may enter the repository.
8. Run exact-head Rust, host, Android ARM64 and complete APK CI; merge only after required checks pass, then verify the staging push workflow.

The Switch-emulator Deep Research final report has not been verified as available in this run; research-dependent format assumptions remain provisional and must be checked against repository evidence and lawful public specifications.

## Known blockers and limits

- The Android launcher is still Kotlin; the Rust NativeActivity build is packaged/validated but is not yet the installed launcher.
- Automatic metadata-NCA discovery and full package-to-title launch from the Android UI remain incomplete.
- NCA rights processing must continue to require user-supplied keys and authenticated ticket/key relationships; no key extraction or distribution is in scope.
- Full Horizon service coverage, broad AArch64 instruction coverage, Maxwell/NVN graphics translation and production GPU submission remain incomplete.
- No physical Nothing Phone 3a execution, commercial Switch-game compatibility, native-resolution performance or native frame-cadence measurement is claimed.
- Preserve the conservative 4 GiB guest-memory ceiling and native resolution/frame cadence; do not enable frame generation or FPS unlocking.

## Current PR / CI handoff

- This file is a handoff record, not evidence of implementation or device compatibility.
- The next code change must be a focused Phase 3.24 feature PR based on the verified staging HEAD above.
- Do not duplicate Phase 3.21–3.23 work. Inspect the latest branch, PRs and workflow results before opening that PR.
