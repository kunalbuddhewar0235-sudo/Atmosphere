# Phase 2.17 — CNMT trailing SHA-256 verification

## Format contract

Atmosphere NCM's `ContentMetaAccessor` computes the digest address after the extended-data region. The packaged CNMT layout is therefore:

1. PackagedContentMetaHeader.
2. Type-specific extended header.
3. Packaged content records.
4. Content-meta records.
5. Type-specific extended data (where the CNMT type defines it).
6. The final 32-byte SHA-256 digest.

The digest covers every byte before the final digest field. This is separate from:
- the NCA main-header Sign1 signature;
- NCA section hierarchical hashes;
- each PackagedContentInfo SHA-256 digest of the complete stored NCA.

## Implementation

`CnmtTrailingDigestVerifier` hashes the bounded CNMT byte buffer excluding its final 32 bytes and compares the result to the stored digest using an accumulated difference. The reader already caps CNMT input at 16 MiB, so the verifier has a fixed upper bound and performs no package-sized allocation.

Meta-NCA extraction now rejects a structurally parseable CNMT if this digest does not match. The Android inspection report exposes the verified status and a distinct `cnmtDigestMismatch` error.

## Regression coverage

Host tests cover a valid digest, mutation of the CNMT body, mutation of the stored digest, null input, and a truncated CNMT. Existing Meta-NCA fixtures now generate valid trailing digests before extraction.

## Limits

This verifies the packaged CNMT trailing digest only. It does not implement type-specific interpretation of Patch/Delta/SystemUpdate extended data, ticket/title-key rights, content installation, ExeFS/RomFS extraction, guest process startup, or game launch. No device-wide test is run at this stage; that remains deferred until the complete application is ready.
