# Phase 2.01 — bounded PFS0 entry-range reads

**Baseline:** `android/phase-2.00-pfs0-package-reader`  
**Goal:** Enable large package entries to be inspected and consumed in bounded memory.

## Change

Add `Pfs0Archive::readEntryRange`, which reads a validated slice of a named PFS0 entry directly into caller-owned storage. It does not allocate a buffer proportional to the NCA/ExeFS entry size. Callers can use a small fixed-size buffer to inspect headers and stream later sections.

The API rejects missing entries, ranges beyond the selected entry, non-empty reads with a null destination, source-size changes, and failed underlying reads. Zero-byte reads at the exact entry end are valid.

## Validation

The native PFS0 regression suite verifies:
- Sequential reads across an entry in separate chunks.
- Exact-end zero-byte reads and out-of-bounds ranges.
- Integer-overflow-shaped offsets.
- Null destination rejection and missing-entry handling.
- Underlying read failure and changed-source-size rejection.

## Explicit limits

This remains a PFS0 metadata and byte-range reader. It does not implement XCI partition parsing, NCA decryption, key derivation, integrity/signature verification, ExeFS/NSO parsing, NPDM process creation, Horizon services, or game launch. Reading a PFS0 entry is not evidence that its contents are authenticated or executable.

A file-backed `ReadOnlyByteSource` should retain a stable open source for the archive's lifetime. The current interface detects source-size changes but does not detect same-size in-place modifications; content integrity and source identity must be established by the caller or a future source-identity contract.
