# Phase 2.14 — bounded Maxwell decoder output allocation

## Finding

Pushbuffer ingestion already caps the decoded input to 1,048,576 32-bit words and Phase 2.13 reduced command staging memory. The decoder nevertheless grew its `MethodWrite` vector incrementally. Repeated vector growth can temporarily retain old and new buffers while decoding, increasing avoidable peak memory.

## Change

The decoder now reserves once using `min(wordCount, maxWrites)`. This is a proven upper bound: every emitted method write consumes at least one input word, and the caller's write limit is enforced before each emission. The decoder catches `std::bad_alloc` from this bounded reservation and returns `allocationFailure` rather than allowing that allocation exception to escape the decoder boundary.

The default write ceiling remains 65,536, so reservation is at most 65,536 MethodWrite records (and is smaller for shorter buffers). The absolute input ceiling and packet semantics are unchanged.

## Regression coverage

Tests cover a zero write budget, an exact write budget across multiple packets, and the existing overflow/truncation/opcode cases. The full Maxwell decoder and register-dispatch regression target remains part of unified CI.

## Scope

This is a parser allocation/peak-memory improvement only. It does not add guessed Maxwell method semantics, render-target formats, GPU submission, or a claim of guest game rendering.
