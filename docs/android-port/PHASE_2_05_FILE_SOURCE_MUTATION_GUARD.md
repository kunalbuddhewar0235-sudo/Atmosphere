# Phase 2.05 — opened package file mutation guard

## Finding

The PFS0 parser already binds metadata to the exact source object and checks file size around reads. A same-size in-place overwrite of the underlying file could still leave the descriptor length unchanged and allow stale parsed metadata to be paired with changed bytes.

## Correction

- `FileDescriptorByteSource` snapshots device/inode, length, modification time and change time when it duplicates the supplied descriptor.
- `size()` and `readAt()` reject a source whose stat fingerprint no longer matches.
- `readAt()` checks the fingerprint before and after its bounded `pread()` loop, including after EINTR/short-read handling.
- Move construction/assignment transfer the snapshot with the descriptor; moved-from and closed sources become invalid.

## Regression coverage

Added a same-size in-place overwrite test. It verifies the file length remains constant while the source invalidates and rejects subsequent reads. Existing tests continue to cover independent file position, descriptor ownership, move semantics and truncation.

## Contract

The stat fingerprint is a practical mutation detector, not cryptographic content authentication. The backing file must remain immutable for the source lifetime. A privileged or unusual writer capable of restoring timestamps can defeat metadata-based detection; cryptographic NCA/section integrity verification remains separate work.

## Device and memory impact

No file contents are cached or copied. Each source validation performs a small `fstat()`; read payloads still use bounded `pread()`. This adds metadata syscall overhead but does not scale RAM use with NSP/NCA size.
