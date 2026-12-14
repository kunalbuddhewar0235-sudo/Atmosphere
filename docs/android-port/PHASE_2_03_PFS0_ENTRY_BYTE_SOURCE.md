# Phase 2.03 — Bounded PFS0 entry byte source

## Scope

Provide a zero-copy random-access view of one validated PFS0 entry so downstream content readers can consume NCA bytes without materializing the complete package entry.

## Change

`Pfs0EntryByteSource` binds a parsed archive entry to its parent `ReadOnlyByteSource` and exposes only the entry-relative byte range. It validates the entry's absolute offset and extent against the parsed data region and original source size. Reads reject out-of-range spans and fail closed when the parent source size changes before or during a read.

The view is non-owning: both the parent archive metadata and source must outlive the view. Same-size content rewrites still require the caller's immutable-source guarantee.

## Validation

Native regression coverage checks:
- Exact entry-relative offset translation.
- Successful bounded reads across an entry.
- Rejection of reads that cross the entry boundary.
- Correct zero-length read behavior.
- Missing-entry rejection.
- Invalidation after the backing package size changes.

## Boundaries

This component reads raw entry bytes only. NCA decryption, rights/key verification, NCA filesystem parsing, CNMT/update/DLC layering and executable extraction are separate stages.
