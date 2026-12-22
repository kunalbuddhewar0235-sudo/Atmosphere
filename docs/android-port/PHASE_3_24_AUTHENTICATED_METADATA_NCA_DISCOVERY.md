# Phase 3.24 — Authenticated metadata-NCA discovery and VerifiedCnmt selection

## Objective

Close the gap between a selected NSP/PFS0 package and the existing authenticated title runtime. The outer package does not provide a trusted content catalog until a metadata NCA is opened and its contained CNMT is verified.

## Discovery pipeline

1. Enumerate bounded outer PFS0 entries ending in `.nca`.
2. Open each as a bounded random-access source. Authenticate its decrypted NCA main header with production Sign1.
3. Use the signed NCA content type only as a routing hint. Non-Meta NCA files are skipped without hashing their full section.
4. For signed Meta NCA candidates, reopen the same source through the fail-closed authenticated filesystem API. Recheck Sign1, decrypt the selected filesystem, and verify its Hierarchical-SHA256 integrity tree.
5. Parse the inner PFS0, require one CNMT entry, verify its trailing SHA-256 digest, and structurally parse it into the opaque `VerifiedCnmt` type.
6. Report all discovered records in deterministic title-ID/version order. A package can contain multiple title/update/DLC metadata records, so callers must explicitly select the desired index; the loader never silently chooses the newest one.
7. Feed the selected `VerifiedCnmt` into the existing full package catalog reconciliation and authenticated Program NCA → NPDM → NSO → process-memory path.

## Android bridge

The JNI entry point duplicates the SAF package descriptor and transfers only the duplicate to Rust. It passes selected `prod.keys` bytes through a bounded 1 MiB input buffer, clears temporary key buffers after the call, and returns compact verified-title summaries. The unified one-tap diagnostics now include this scan.

## Safety and limits

- A decrypted NCA header without a valid production Sign1 is never used for metadata routing.
- A Meta NCA does not produce a discovery unless its section integrity and inner CNMT digest/structure all pass.
- The metadata scan does not yet decrypt title executables or start a game.
- This milestone targets NSP/PFS0. XCI secure-HFS0-to-PFS0 title loading is still a separate integration step.
- Retail XCI CardHeader RSA authentication, ticket/title-key provenance, unsupported NCA generations, decompression gaps, additional relocations, full Horizon services, and Maxwell/NVN rendering remain unfinished.
- The installed Activity is still Kotlin; the runtime core and this package/CNMT discovery layer are Rust.

## Validation intent

Host Rust regression tests cover entry filtering, CNMT-name selection, candidate bounds, and rejecting unverified candidates. The CI pipeline must pass the full Rust suite, Android ARM64 core/native build, JNI linkage, and complete debug APK packaging before merge.
