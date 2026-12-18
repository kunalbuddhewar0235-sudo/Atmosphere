# Phase 2.21 — Container-agnostic CNMT content hash verification

## Scope

This phase adds a bounded SHA-256 verifier for an already resolved NCA entry exposed as a `ReadOnlyByteSource`. It complements the existing PFS0 archive/name-based verifier and can be called with either `Pfs0EntryByteSource` or `Hfs0EntryByteSource`.

## Behavior

- Rejects zero-sized records and sizes outside the CNMT unsigned 40-bit range.
- Requires the entry view to remain stable and its size to match the CNMT record.
- Reads at most 1 MiB per iteration using a reusable buffer.
- Checks source stability and size before and after every read.
- Verifies the complete entry SHA-256 against the CNMT PackagedContentInfo hash.
- Reports bytes hashed on stream, source-change and digest-mismatch outcomes.
- Does not materialize the full NCA or require container-specific archive APIs.

## Integration boundary

The new `verifyEntry(ReadOnlyByteSource, CnmtContentRecord)` overload is a reusable primitive. The package-catalog reconciliation step still performs metadata-only matching during normal package inspection; it does not implicitly hash multi-gigabyte content files. A later explicit verification operation can open each catalog entry through `SwitchPackageNcaSource::openEntry` and pass the resulting PFS0/HFS0 view into this routine.

## Tests

Host-native tests cover multi-chunk success, digest mismatch, entry-size mismatch, invalid chunk sizes, and a source invalidated during a read. Existing PFS0 archive-streaming tests remain in place.

## Not included

No automatic full-package hashing is triggered from the normal inspector. NCA decryption, rights/title-key processing, content extraction, ExeFS/RomFS parsing, guest launch, and full game compatibility remain separate milestones. Device-wide testing remains deferred until the application is complete.
