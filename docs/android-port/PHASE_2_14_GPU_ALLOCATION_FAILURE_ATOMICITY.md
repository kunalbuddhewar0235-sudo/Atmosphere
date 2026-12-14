# Phase 2.14 — guest GPU allocation failure atomicity

## Change
The guest GPU memory region and handle-allocation mapping paths now translate `std::bad_alloc` into the existing `MemoryReport` failure contract (`outOfMemory`) instead of allowing allocation exceptions to escape through the runtime.

## Invariants
- Failed region mapping does not publish a partial region.
- Failed handle allocation does not publish an allocation or consume an allocation generation.
- Existing byte-budget and region-count checks still run before backing storage allocation.
- The allocation path uses a candidate object and publishes only after its byte copy succeeds.

## Regression coverage
A dedicated host test injects a one-shot `std::bad_alloc` into both region mapping and handle allocation. It verifies that neither path publishes bytes, the error result is returned without a second allocation, and the next successful handle allocation still receives generation 1.

## Device relevance
This keeps memory pressure in the bounded graphics-memory subsystem as a normal failure result rather than an uncaught native exception. It does not change the configured guest GPU memory budget or claim a device out-of-memory stress test.
