# Phase 0.98 — SAF descriptor type validation

## Change
`FileDescriptorByteSource` now accepts only regular seekable files. It rejects pipes, directories and other non-regular descriptors during construction, matching the source's use of `pread()` and the JNI error description.

## Regression coverage
A pipe read end and a directory descriptor are rejected; regular temporary files, descriptor duplication, independent file offsets, truncation detection and move semantics remain covered.

## Scope
This does not change Android document URI permission handling and does not assume all DocumentProviders expose regular file descriptors. A provider exposing a non-regular pipe descriptor is reported as unsupported by this random-access PFS0 reader.
