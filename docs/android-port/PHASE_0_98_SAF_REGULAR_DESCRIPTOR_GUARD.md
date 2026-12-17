# Phase 0.98 — SAF descriptor type validation

## Finding

`FileDescriptorByteSource` implements random-access reads with `pread()`.
The constructor previously accepted any descriptor for which `fstat()`
succeeded and `st_size` was non-negative. Pipes, sockets and directories can
pass those checks even though they are not regular seekable file sources.
Their first PFS0 read would fail later with an opaque low-level error.

## Fix

The constructor now requires `S_ISREG(metadata.st_mode)` before retaining the
duplicated descriptor. Unsupported non-regular descriptors are closed and
reported as an invalid byte source. This makes the random-access contract
explicit and fails before package parsing starts.

## Regression coverage

The host-native file-source test verifies rejection of a pipe read descriptor
and a directory descriptor, including checks that the resulting source cannot
report stable metadata or read bytes. Existing regular-file tests continue to
cover descriptor ownership, random-access offset preservation, empty reads,
same-size mutation detection, truncation detection and move semantics.

## Scope

Some Android DocumentProviders may expose streamed pipe descriptors instead
of regular files. Those descriptors are intentionally unsupported by this
`pread()`-based source; the application must report that limitation rather
than treating a non-seekable stream as a random-access package file. This does
not change persisted URI permission handling or add PFS0 streaming support for
pipe-backed sources.
