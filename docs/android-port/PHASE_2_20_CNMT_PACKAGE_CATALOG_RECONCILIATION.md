# Phase 2.20 — CNMT-to-package catalog reconciliation

## Scope

This phase reconciles the content IDs and sizes from a structurally verified CNMT with the already enumerated NCA entries in an NSP/PFS0 package or an XCI secure HFS0 partition.

## Validation

- Each content ID is rendered as its Atmosphère NCM lowercase hexadecimal NCA filename.
- Every CNMT content record must resolve to exactly one non-empty NCA entry in the package catalog.
- Duplicate CNMT content IDs and ambiguous duplicate package filenames are rejected.
- The package entry size must equal the CNMT's unsigned 40-bit content size.
- The verifier uses a bounded hash map and set; it does not allocate buffers based on CNMT content sizes.
- Empty content lists are accepted and reported as zero records.

## Runtime behavior

The package inspector reports the count of matched CNMT references separately from CNMT parse and digest status. Missing entries or size mismatches are not misreported as a CNMT parse failure.

This step is metadata-only: it does not read or hash the full NCA payloads. Streaming CNMT hash verification remains a distinct operation and is not silently enabled during ordinary package inspection, avoiding an implicit full-package I/O pass on mobile devices.

## Validation coverage

Host-native tests cover lowercase name rendering, valid matching, unrelated package entries, missing content, size mismatch, duplicate package entries, duplicate CNMT IDs, invalid zero-sized records, and empty content lists.

XCI entries are taken only from the secure HFS0 catalog that was already validated by the package resolver. This phase does not relax XCI partition verification.

## Remaining work

This does not implement title-key/ticket processing, NCA payload decryption, content extraction, Delta nested semantics, DataPatch layouts, ExeFS/RomFS extraction, guest process initialization, full Horizon service coverage, complete shader translation, or commercial game launch. Comprehensive device testing remains deferred until the complete application is ready.
