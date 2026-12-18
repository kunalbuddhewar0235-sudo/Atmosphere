# Phase 2.17 — CNMT trailing SHA-256 verification

## Verified layout and hash coverage

The CNMT file ends with a 0x20-byte SHA-256 digest. The verifier hashes every preceding CNMT byte, from offset 0 through (but excluding) the trailing digest. This includes the packaged header, extended header, content records, content-meta records, and any type-specific extended-data bytes.

The implementation follows two source references:

- Atmosphère's `ncm_content_info_data.hpp` defines `ncm::Digest` as `crypto::Sha256Generator::HashSize` bytes.
- Atmosphère's `ncm_content_meta.hpp` computes the digest address as the extended-data end and the packaged CNMT reader's size calculation includes the digest.
- The CNMT format reference documents the final 0x20-byte SHA-256 digest and notes that the production counterpart shares the development CNMT's digest value: https://switchbrew.org/wiki/CNMT

The standalone `CnmtReader` remains a structural parser. `CnmtDigestVerifier` is a separate bounded check so parsing, digest verification, and NCA section integrity remain independently reportable. It compares the calculated hash to the stored tail using a constant-time byte comparison and does not allocate a second CNMT-sized buffer.

## Integration and failure behavior

`NcaMetaNcaReader` now:
1. Requires production NCA Sign1 verification and a successful NCA section hierarchical SHA-256 verification (from the previous milestone).
2. Extracts exactly one bounded `.cnmt` file from the verified PartitionFS data region.
3. Performs structural CNMT parsing.
4. Verifies the trailing SHA-256 over the complete CNMT prefix.
5. Publishes summary and content records only if both structural parsing and trailing-digest verification succeed.

A digest mismatch returns `cnmtDigestMismatch`; the public output summary and record vectors remain cleared. JNI reports `cnmtTrailingDigestVerified=true` only after the digest matches. The app UI displays this result instead of a hard-coded unsupported status.

## Regression coverage

- Known-answer digest match over the header/body prefix.
- Header, record, opaque extended-data and trailing-digest tampering.
- Null, undersized and over-limit inputs.
- Verified Meta NCA extraction with a valid digest.
- Structurally valid CNMT tampering rejected by the Meta reader with empty output records and summary.

## Boundaries

This check does not implement type-specific Patch/Delta/SystemUpdate extended-data parsing, title rights/ticket resolution, AES-CTR-Ex, sparse/patch/compressed NCA storage, content installation, ExeFS/RomFS extraction, guest-process startup, full Horizon services, shader translation, or title launch.

The digest tests use synthetic known-answer fixtures. A retail package/device validation pass has not been run; the user-requested comprehensive device test campaign remains deferred until the complete application is ready. The SHA-256 result is an internal consistency check in addition to the already-verified NCA section hash, not a substitute for NCA Sign1 or section integrity.
