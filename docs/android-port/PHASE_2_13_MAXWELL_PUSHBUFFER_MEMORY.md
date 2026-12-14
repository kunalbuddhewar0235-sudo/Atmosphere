# Phase 2.13 — Maxwell pushbuffer ingestion memory footprint

## Finding

Mapped pushbuffer ingestion previously materialized both a byte vector and a decoded uint32 vector for the same command stream. At the absolute 1,048,576-word ceiling, these two staging buffers alone could occupy approximately 8 MiB, excluding the decoded packet/write representation.

## Correction

- Allocate the final uint32 word buffer once.
- Read the validated mapping snapshot directly into the byte representation of that buffer.
- Decode each little-endian word in place, overwriting only the four bytes already consumed for that word.
- Retain the exact validated mapping-generation read path, absolute word ceiling, and allocation-failure handling.

## Validation

The existing Maxwell mapped-command regression covers successful SET_OBJECT and vertex-stream decoding, unmapped/out-of-range input, stale mapping generation rejection after same-VA replacement, malformed payload handling, and a caller attempting to raise the absolute word limit. The unified native C++ CI will rerun this suite on the new commit.

## Device impact

The two command-stream staging buffers are reduced to one, saving up to 4 MiB at the absolute decoder ceiling. The decoded writes and packet results still require their own storage. The optimization performs no forced FPS or refresh-rate changes and does not alter the guest memory budget.
