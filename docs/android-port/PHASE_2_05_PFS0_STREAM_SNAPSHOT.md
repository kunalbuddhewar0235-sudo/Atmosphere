# Phase 2.05 — PFS0 streaming metadata snapshot across visitor re-entry

## Finding

forEachEntryChunk retained a pointer into entries_ while invoking a caller-supplied visitor. A visitor can re-enter parse(), whose successful commit swaps entries_ and invalidates that pointer. The same re-parse replaces the archive's current source-size and data-offset fields while the original stream is active.

## Correction

The streaming path now snapshots parsed source size, data-region offset, entry offset and entry size before calling external code. An admitted stream stays bound to the exact source and metadata snapshot that produced it, even if the callback reparses the archive. Source-size changes on the original source still abort the stream.

## Regression

A large synthetic NCA entry is streamed while the first visitor invocation reparses the same archive object from a valid, same-sized PFS0 source with a different entry offset and size. The active stream must finish using the original metadata, while the replacement parse remains committed.

## Memory behavior

Only four scalar metadata values are copied. NCA bytes are not duplicated and the fixed chunk buffer is unchanged.
