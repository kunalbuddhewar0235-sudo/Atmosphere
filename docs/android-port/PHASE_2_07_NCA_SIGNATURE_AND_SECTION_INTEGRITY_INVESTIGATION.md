# Phase 2.07 — NCA signature and section-integrity investigation

## Purpose

This phase records the existing Atmosphère NCA verification contract before connecting any new verifier to the Android inspector. It is an implementation investigation, not a claim that Peanuts Atmosphere currently verifies NCA signatures or section contents.

## Findings from the repository source

### NCA header Sign1

`libraries/libstratosphere/include/stratosphere/fssystem/fssystem_nca_file_system_driver.hpp` defines the NCA crypto configuration contract:

- RSA-2048 modulus size is taken from `crypto::Rsa2048PssSha256Verifier::ModulusSize`.
- `Header1SignatureKeyGenerationMax` is 1, so the configuration contains two generation-indexed header-signature modulus pointers.
- The public exponent storage is three bytes.
- `VerifySign1Function` is a callback taking signature bytes, data bytes and the header signature key generation.

`libraries/libstratosphere/source/fssrv/fssrv_nca_crypto_configuration.cpp` contains separate development and production modulus tables and the corresponding default configuration objects. Those base objects leave `verify_sign1` null. Atmosphère completes the crypto configuration in `libraries/libstratosphere/source/fssystem/fssystem_crypto_configuration.cpp`: `GetNcaCryptoConfiguration(prod)` copies the base configuration and installs `VerifySign1Prod` or `VerifySign1Dev`.

Each installed callback selects `header_1_sign_key_moduli[generation]`, uses the configured public exponent and calls `crypto::VerifyRsa2048PssSha256`. The source therefore contains an existing RSA-PSS/SHA-256 verifier and generation-to-modulus mapping. The Android port should reuse this primitive rather than invent RSA-PSS arithmetic.

`libraries/libstratosphere/source/fssystem/fssystem_nca_reader.cpp` requires a non-null `verify_sign1` callback, validates the header-signature generation against the configured maximum, then calls the callback with:

- signature: `NcaHeader::header_sign_1`;
- message start: the address of `NcaHeader::magic`;
- message size: `NcaHeader::Size - HeaderSignSize * HeaderSignCount`;
- key generation: `header1_signature_key_generation`.

For the Nintendo NX build path, a false callback result rejects the NCA with the header Sign1 verification failure. The host-tool branch can permit an unsigned header when its `is_unsigned_header_available_for_host_tool` override is true; `GetNcaCryptoConfiguration` sets that field true for non-NX builds. The Android acceptance path must explicitly reject failed Sign1 verification and must not inherit the non-NX unsigned-header override.

The repository's verifier wrapper is in `libraries/libvapours/include/vapours/crypto/crypto_rsa_pss_sha256_verifier.hpp`, with its generic RSA-PSS implementation and RSA calculator in the adjacent Vapours headers. Before exposing it through Android JNI, its minimum compile dependencies, signature padding parameters, public-key selection, input bounds and failure behaviour must be proven with independent fixtures.
 
### Sign2 and the header target hash

The NCA reader exposes the raw Sign2 signature and a function that computes its SHA-256 target hash over the same NCA header body region. This investigation has not yet traced a complete Sign2 verification caller and does not claim Sign2 authentication is implemented by the Android app.

### Section filesystem-header hash

`NcaFsHeaderReader::Initialize` in `fssystem_nca_reader.cpp` reads one section filesystem header, computes SHA-256 over the complete `NcaFsHeader` object and compares it against the corresponding hash stored in the main NCA header. This is a hash check of section-header metadata; it is not by itself verification of the section's file data.

### Section data integrity layers

`NcaFileSystemDriver::CreateStorageByRawStorage` in `fssystem_nca_file_system_driver.cpp` selects a data-verification storage by the section hash type:

- hierarchical SHA-256 uses `CreateSha256Storage` and `HierarchicalSha256Storage`, with the section master hash, hash/data regions and declared block size;
- hierarchical integrity uses `CreateIntegrityVerificationStorage` and `HierarchicalIntegrityVerificationStorage`, with explicit layer metadata and bounded region checks.

The verification layer is distinct from the separate AES-XTS/AES-CTR decryption path and from patch/sparse/compression storage construction.

## Peanuts Atmosphere implementation status

The current development branch adds a narrow production Sign1 verifier in `switch_nca_header_signature.cpp`:

- Reuses Atmosphère's Vapours `VerifyRsa2048PssSha256` implementation.
- Uses the two production public header-signature moduli in the source's generation-indexed table and exponent `0x010001`.
- Verifies the 0x100-byte Sign1 signature against the 0x200-byte NCA header body beginning at offset 0x200.
- Rejects null/short buffers, unsupported key generations and signature mismatches.
- Reports Sign1 status separately from structural parsing; a signature mismatch does not silently become a verified header.
- Adds an independent synthetic RSA-PSS/SHA-256 fixture test with altered-message, altered-signature, short-header and unsupported-generation negative cases.

This is a source change awaiting the branch CI and real-device validation. It does not yet establish that a real user-selected NCA passes the production signature check.

The Android Phase 2.06 path still uses only the explicitly selected `header_key` from the user's `prod.keys`. No private key material is needed or accepted for RSA signature verification, and no private material is embedded in the app.

Not yet implemented in the Android inspector:
- Sign2 verification;
- NCA section-header SHA-256 comparison;
- hierarchical section-data integrity verification;
- CNMT/rights processing, AES-CTR section-data decryption, ExeFS/RomFS extraction or title launch.

## Next evidence gates

1. Trace the exact production caller that supplies `NcaCryptoConfiguration::verify_sign1` and confirm generation-to-modulus selection without importing private material.
2. Add independent Sign1 fixtures for valid, altered-message, altered-signature, unsupported-generation and malformed-length cases.
3. Prove that failure is transactional: no metadata or verified-state flag is published when signature validation fails.
4. Add real NCA section-header fixtures and independently generated hierarchical SHA-256/integrity fixtures before exposing section verification through Android JNI.
5. Keep raw header parsing, signature authentication, section-header hash validation and section-data integrity as separate result fields.

Until these gates pass, the app must continue to report these checks as not verified. This document does not claim NCA authenticity or commercial title compatibility.
