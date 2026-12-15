# Phase 2.07 — NCA signature and section-integrity investigation

## Purpose

This phase records the existing Atmosphère NCA verification contract before connecting any new verifier to the Android inspector. It is an implementation investigation, not a claim that Peanuts Atmosphere currently verifies NCA signatures or section contents.

## Findings from the repository source

### NCA header Sign1

`libraries/libstratosphere/include/stratosphere/fssystem/fssystem_nca_file_system_driver.hpp` defines the NCA crypto configuration contract:

- RSA-2048 modulus size is taken from `crypto::Rsa2048PssSha256Verifier::ModulusSize`.
- `Header1SignatureKeyGenerationMax` is 1, so the configuration contains two generation-indexed header-signature modulus pointers.
- The public exponent storage is three bytes.
- `VerifySign1Function` is a caller-supplied callback taking signature bytes, data bytes and the header signature key generation.

`libraries/libstratosphere/source/fssrv/fssrv_nca_crypto_configuration.cpp` contains separate development and production modulus tables and the corresponding default configuration objects. Both default configurations initialise `verify_sign1` to `nullptr`. The modulus tables alone therefore do not constitute an active verifier; the consumer must supply the callback.

`libraries/libstratosphere/source/fssystem/fssystem_nca_reader.cpp` requires a non-null `verify_sign1` callback, validates the header-signature generation against the configured maximum, then calls the callback with:

- signature: `NcaHeader::header_sign_1`;
- message start: the address of `NcaHeader::magic`;
- message size: `NcaHeader::Size - HeaderSignSize * HeaderSignCount`;
- key generation: `header1_signature_key_generation`.

For the Nintendo NX build path, a false callback result rejects the NCA with the header Sign1 verification failure. A host-tool-only unsigned-header override exists behind a non-NX compile guard and must not be copied into the Android acceptance path.

The repository also provides `crypto::VerifyRsa2048PssSha256` wrappers in `libraries/libvapours/include/vapours/crypto/crypto_rsa_pss_sha256_verifier.hpp`. A future Android integration must prove compatible signature padding, modulus/exponent selection, input bounds and failure behaviour with independent fixtures before using this primitive.

### Sign2 and the header target hash

The NCA reader exposes the raw Sign2 signature and a function that computes its SHA-256 target hash over the same NCA header body region. This investigation has not yet traced a complete Sign2 verification caller and does not claim Sign2 authentication is implemented by the Android app.

### Section filesystem-header hash

`NcaFsHeaderReader::Initialize` in `fssystem_nca_reader.cpp` reads one section filesystem header, computes SHA-256 over the complete `NcaFsHeader` object and compares it against the corresponding hash stored in the main NCA header. This is a hash check of section-header metadata; it is not by itself verification of the section's file data.

### Section data integrity layers

`NcaFileSystemDriver::CreateStorageByRawStorage` in `fssystem_nca_file_system_driver.cpp` selects a data-verification storage by the section hash type:

- hierarchical SHA-256 uses `CreateSha256Storage` and `HierarchicalSha256Storage`, with the section master hash, hash/data regions and declared block size;
- hierarchical integrity uses `CreateIntegrityVerificationStorage` and `HierarchicalIntegrityVerificationStorage`, with explicit layer metadata and bounded region checks.

The verification layer is distinct from the separate AES-XTS/AES-CTR decryption path and from patch/sparse/compression storage construction.

## Current Peanuts Atmosphere status

The Android Phase 2.06 path decrypts and structurally parses the bounded NCA header region. It does not currently provide:
- Sign1 RSA-PSS verification;
- Sign2 verification;
- NCA section-header SHA-256 comparison;
- hierarchical section data verification;
- CNMT/rights processing, AES-CTR section-data decryption, ExeFS/RomFS extraction or title launch.

No private key material is needed or accepted for header signature verification. The application must not copy development/production key tables or private secrets into its UI. User-supplied `prod.keys` is currently used only for the explicitly selected `header_key` value.

## Next evidence gates

1. Trace the exact production caller that supplies `NcaCryptoConfiguration::verify_sign1` and confirm generation-to-modulus selection without importing private material.
2. Add independent Sign1 fixtures for valid, altered-message, altered-signature, unsupported-generation and malformed-length cases.
3. Prove that failure is transactional: no metadata or verified-state flag is published when signature validation fails.
4. Add real NCA section-header fixtures and independently generated hierarchical SHA-256/integrity fixtures before exposing section verification through Android JNI.
5. Keep raw header parsing, signature authentication, section-header hash validation and section-data integrity as separate result fields.

Until these gates pass, the app must continue to report these checks as not verified. This document does not claim NCA authenticity or commercial title compatibility.
