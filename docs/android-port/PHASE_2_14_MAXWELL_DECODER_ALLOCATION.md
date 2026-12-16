# Phase 2.14 — bounded Maxwell decoder output allocation

## Finding

Pushbuffer input is capped at 1,048,576 words, but decoded method writes were accumulated through incremental vector growth. On memory-constrained Android devices, repeated growth can cause avoidable allocations and transient copies.

## Change

The decoder reserves once using `min(wordCount, maxWrites)`. Each emitted write consumes at least one input word, so this is a safe upper bound. A failed reservation returns `allocationFailure`; packet decoding remains transactional and no partial writes are exposed.

## Regression coverage

The regression suite covers a zero write budget and an exact write budget across multiple packets, in addition to existing truncation, overflow, opcode and register-dispatch cases.

## Scope

This is a bounded parser-allocation improvement. It does not add Maxwell method semantics, Vulkan submission, shader translation, or commercial-game compatibility.
