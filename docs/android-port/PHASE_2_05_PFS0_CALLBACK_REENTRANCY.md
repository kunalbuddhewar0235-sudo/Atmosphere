# Phase 2.05 — PFS0 callback re-entrancy and stream generation

## Finding

PFS0 chunk streaming passed a reference to chunk data into caller-provided visitor code, then continued to access the archive's entry vector and current data-region metadata. A visitor can synchronously call `parse()` on the same archive. A successful reparse swaps the entry vector, invalidating the stream's entry pointer and changing the metadata used for subsequent chunks.

## Change

The archive now tracks a monotonically advancing committed-parse generation. Chunk streaming snapshots the selected entry offset/size, data-region base, source size and generation before invoking callbacks. It checks the generation before reads and immediately after each visitor returns. If the callback committed a reparse, streaming returns the new `ArchiveChanged` result before another chunk uses stale state.

The parser's transactional behavior remains unchanged: failed reparses do not advance the generation or discard the last-known-good archive.

## Regression coverage

A deterministic test reparses the same archive object from inside the first streaming callback. The outer stream must return `ArchiveChanged`, invoke the visitor only once, and leave the newly parsed archive bound to its new source.

## Scope

This is a same-thread callback-reentrancy safeguard. The archive remains externally synchronized; this change does not make concurrent cross-thread parse/read operations data-race safe. It does not implement NCA decryption, CNMT parsing, rights processing, or title launch.
