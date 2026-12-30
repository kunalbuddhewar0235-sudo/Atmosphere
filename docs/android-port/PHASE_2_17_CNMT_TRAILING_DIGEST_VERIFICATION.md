# Phase 2.17 — CNMT trailing SHA-256 verification

## Verified layout and hash coverage

The CNMT file ends with a 0x20-byte SHA-256 digest. The verifier hashes every preceding CNMT byte, from offset 0 through (but excluding) the trailing digest. This includes the packaged header, extended header, content records, content-meta records, and any type-specific extended-data bytes.

The implementation follows two source references:

- Atmosphère's `ncm_content_info_data.hpp` defines `ncm::Digest` as `crypto::Sha256Generator::HashSize` bytes.
- Atmosphère's `ncm_content_meta.hpp` computes the digest address as the extended-data end and the packaged CNMT reader's size calculation includes the digest.
- The CNMT format reference documents the final 0x20-byte SHA-256 digest and notes that the production counterpart shares the development CNMT's digest value: https://switchbrew.org/wiki/CNMT

The standalone `CnmtReader` remains a structural parser. `CnmtDigestVerifier` is a separate bounded check so parsing, digest verification, and NCA section integrity remain independently reportable. It compares the calculated hash to the stored tail using a constant-time byte comparison and does not allocate a second CNMT-sized buffer.

## Integration and failure behavior

The Switchbrew CNMT format description distinguishes development and production CNMT files: the trailing 0x20-byte digest is calculated for the development file, and the production counterpart shares that digest value. Consequently, a byte-for-byte recomputation against a production CNMT can legitimately differ even when the production metadata bytes are authentic. See [Switchbrew CNMT](https://switchbrew.org/wiki/CNMT).

Atmosphère's NCM reader also treats the packaged digest as a field at the end of the extended-data region, but its common production metadata-read path deliberately reads only through `GetExtendedDataOffset()`, excluding extended data and the trailing digest. The full-file helper reads all bytes, without making a local digest equality check. See [Atmosphère's NCM content-meta utilities](https://github.com/Atmosphere-NX/Atmosphere/blob/5a18bc2f00f87a53d229c65d8060e29eeff40b17/libraries/libstratosphere/source/ncm/ncm_content_meta_utils.cpp) and [PackagedContentMetaReader](https://github.com/Atmosphere-NX/Atmosphere/blob/5a18bc2f00f87a53d229c65d8060e29eeff40b17/libraries/libstratosphere/include/stratosphere/ncm/ncm_content_meta.hpp).

`NcaMetaNcaReader` now applies an explicit `CnmtDigestPolicy`:
1. The production inspector first requires production NCA Sign1 verification and successful NCA section HierarchicalSha256 verification.
2. It extracts exactly one bounded `.cnmt` file from that verified PartitionFS section.
3. It performs bounded structural CNMT parsing.
4. It computes the trailing SHA-256 for diagnostics. A matching digest is reported as `verified`. A mismatch in strict mode remains fatal. A mismatch in the production-signed path is reported as `inheritedDevelopmentDigest`; `cnmtTrailingDigestVerified` remains false because the production bytes did not match the inherited digest.
5. It still validates the CNMT type-specific extended header and nested extended data before publishing any parsed metadata.

This production exception does not accept unauthenticated metadata or skip a content hash. The exact CNMT bytes are covered by the already-verified production NCA Sign1/header and the verified NCA section hash. Structural bounds, recognized extended-header layout, package catalog reconciliation, and each requested referenced-content SHA-256 check remain separate gates. The standalone `CnmtDigestVerifier` remains strict and is still used for an explicit development-CNMT byte-match check.

In strict mode, a digest mismatch returns `cnmtDigestMismatch`; the public output summary and record vectors remain cleared. In production mode, the JNI report records `cnmtTrailingDigestStatus=inheritedDevelopmentDigest` and leaves `cnmtTrailingDigestVerified=false`.

## Regression coverage

- Known-answer digest match over the header/body prefix.
- Header, record, opaque extended-data and trailing-digest tampering.
- Null, undersized and over-limit inputs.
- Verified Meta NCA extraction with a locally matching digest.
- Strict-mode rejection of a structurally valid but mismatched digest, with empty output records and summary.
- Production-policy acceptance of the inherited development digest, preserving the actual mismatch status and continuing to strict structural/extended-header validation.
- Invalid extended-header and nested Patch extended-data layouts remain rejected before output publication.

## Boundaries

This check does not implement type-specific Patch/Delta/SystemUpdate extended-data parsing, title rights/ticket resolution, AES-CTR-Ex, sparse/patch/compressed NCA storage, content installation, ExeFS/RomFS extraction, guest-process startup, full Horizon services, shader translation, or title launch.

The digest tests use synthetic known-answer fixtures. A retail package/device validation pass has not been run; the user-requested comprehensive device test campaign remains deferred until the complete application is ready. The SHA-256 result is an internal consistency check in addition to the already-verified NCA section hash, not a substitute for NCA Sign1 or section integrity.
