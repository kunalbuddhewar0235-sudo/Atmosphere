# Phase 2.04 — PFS0 source identity and stale metadata isolation

## Finding

The parser intentionally commits metadata transactionally: a failed re-parse leaves the last known-good entry table available. Before this phase, subsequent read APIs compared only source byte length. A different package with the same length could therefore be accepted with stale offsets and names after a failed re-parse.

## Correction

- A successful parse records the exact ReadOnlyByteSource object that produced the metadata.
- readEntry and forEachEntryChunk reject a different source object even when its length matches.
- Pfs0EntryByteSource construction requires the same source object as the archive parse.
- A failed re-parse still preserves the last committed archive and its source binding.

## Regression coverage

The test parses a valid archive, attempts a same-length re-parse with invalid magic, and verifies that reads and zero-copy views against the replacement source fail with source-changed semantics while reads against the original source still succeed.

## Lifetime and immutability contract

The source object used to parse the archive must remain alive while reads or entry views use its metadata. Same-size byte mutations within the same source object cannot be detected by size and identity checks; callers must continue to provide an immutable source during archive use.

## Device impact

The change adds one non-owning source pointer to archive metadata and compares it on entry operations. It adds no package copies, per-chunk allocations, or additional file I/O, preserving bounded-memory behavior for large NSP files on Android.
