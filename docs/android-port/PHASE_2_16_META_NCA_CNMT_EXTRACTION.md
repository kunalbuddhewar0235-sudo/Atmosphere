# Phase 2.16 — verified Meta NCA CNMT extraction

## Package catalog and Meta candidate selection

- The package reader parses NSP/PFS0 or XCI root/secure HFS0 once and retains the validated archive metadata.
- It enumerates every non-empty `.nca` entry without loading package contents into memory.
- The inspector filters the catalog by Atmosphère's conventional `.cnmt.nca` suffix. It rejects zero candidates and ambiguous multiple candidates.
- It opens the selected entry as a zero-copy source view, then decrypts and structurally validates its NCA main header.
- The NCA content type is acted on only after production Sign1 verification. The authenticated content type must be Meta (1); filename suffix alone is only a selection hint.

## Verified PartitionFS boundary

The inspector considers only NCA filesystem sections whose decrypted FsHeader describes PartitionFS (1), HierarchicalSha256Hash (2), and either unencrypted data (1) or AES-CTR data (3).

Before a PartitionFS view is created:
- The section's FsHeader must already match the SHA-256 digest stored in the authenticated main header.
- The NCA Sign1 signature must be verified.
- The section's hierarchical master hash and all data-block hashes must pass.
- For AES-CTR, requested ranges are decrypted through the existing byte-range callback before the SHA-256 verifier consumes them.
- The verified data-region absolute NCA offset and length are returned from the verifier. The view checks all subsequent reads against those bounds and the original source's stable identity.

A failed integrity result cannot be used to construct the plaintext section view. Unsupported section types, hash algorithms, AES-CTR-Ex, skip-layer-hash, sparse, patch, indirect and compression transformations remain rejected.

## CNMT extraction

The verified PartitionFS data region is parsed as PFS0. The reader requires exactly one non-empty file whose name ends in `.cnmt`, rejects missing or duplicate entries, and enforces the existing 16 MiB CNMT size limit. It reads only that bounded entry and passes it to the existing structural `CnmtReader`.

The result reports title ID, version, content-meta type, content record count and content-meta record count. The parser preserves opaque extended data and indicates whether the trailing digest is present. The trailing digest is **not independently verified** in this phase; its status is explicitly reported as false. Section-level NCA integrity does not substitute for a separate CNMT digest check.

## Tests and limits

Host-native tests cover multi-NCA enumeration and selecting a non-first `.cnmt.nca` in both PFS0 and XCI secure HFS0, zero-copy entry switching, verified PartitionFS range bounds, successful minimal CNMT extraction, callback-provided plaintext for AES-CTR sections, missing/duplicate/malformed CNMT files, and rejection of unverified sections, non-Meta NCA content, non-PartitionFS, SHA3 and AES-CTR-Ex formats.

This phase does not implement ticket/title-key processing, rights-ID decryption, AES-CTR-Ex, compression, sparse/patch storage, CNMT trailing-digest verification, CNMT patch/delta extended-data interpretation, full content installation, ExeFS/RomFS extraction, guest-process startup, full Horizon services, shader translation, or game launching. The device-wide test campaign remains deferred until the whole app is complete. No commercial game compatibility or sustained-performance claim is made.
