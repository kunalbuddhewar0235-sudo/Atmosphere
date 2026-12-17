# Phase 2.05 — PFS0 callback re-entrancy and stream generation

## Finding

PFS0 chunk streaming invokes caller-provided visitor code and then continues to
use the selected entry's range and archive data-region metadata. A visitor can
synchronously call `parse()` on the same archive. A successful reparse swaps
the entry vector and replaces the metadata used by the active stream.

## Change

The archive now advances a committed-parse generation after each successful
metadata commit. Streaming snapshots the entry offset/size, data-region base,
source size, and generation before calling the visitor. It checks the generation
before the next read and immediately after every callback. A committed reparse
causes the outer operation to return `ArchiveChanged` without reading stale
entry storage or mixing ranges from two packages.

Failed reparses remain transactional and do not advance the generation. The
existing source-stability checks remain in place.

## Regression coverage

A deterministic host-native test reparses the same archive from the first chunk
visitor. The outer stream must return `ArchiveChanged`, invoke the callback
exactly once, and preserve the newly committed source binding and entry index.

## Scope and limitations

This protects same-thread callback re-entrancy. It does not make the archive
safe for concurrent unsynchronized parse/read operations. It does not add NCA
decryption, CNMT parsing, rights handling, or title launch support.
