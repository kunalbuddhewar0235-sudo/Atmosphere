# Phase 0.98 — reject non-regular package descriptors

## Finding

The PFS0 byte source duplicates descriptors and later reads with `pread()`.
The constructor previously accepted any descriptor for which `fstat()`
returned a non-negative size. Pipes and directories could therefore be
reported as valid sources even though they do not provide the regular-file
random-access semantics required by the parser.

## Fix

The constructor now accepts only regular files. The `size()` and
`isStable()` paths also fail closed if the descriptor no longer reports a
regular file. The implementation continues to use `pread()` so successful
reads do not change a shared descriptor's file offset.

## Regression coverage

The host-native descriptor test now verifies that a pipe read end and a
directory descriptor are rejected at construction, while regular temporary
files, duplicate ownership, independent offsets, source-mutation detection,
truncation, and move semantics remain covered.

## Scope

A provider that exposes a pipe/stream rather than a regular random-access
descriptor is reported as unsupported by this PFS0 reader. This does not
attempt to buffer such streams or change Android document URI permissions.
