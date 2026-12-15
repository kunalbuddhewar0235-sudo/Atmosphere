# Phase 2.14 — guest GPU allocation failure atomicity

## Change

The guest GPU memory region and handle-allocation mapping paths translate `std::bad_alloc` into the existing `MemoryReport` failure contract (`outOfMemory`) rather than allowing allocation exceptions to escape through the runtime.

## Invariants

- Failed region mapping does not publish a partial region.
- Failed handle allocation does not publish an allocation or consume an allocation generation.
- Existing byte-budget and region-count checks still run before backing-storage allocation.
- The allocation path publishes only after its backing byte copy succeeds.

## Regression coverage

A dedicated host test injects a one-shot `std::bad_alloc` into both region mapping and handle allocation. It verifies no bytes or mappings are published, the error is returned, and the next successful handle allocation still receives generation 1.

## Device relevance

This keeps bounded graphics-memory allocation pressure as an ordinary failure result rather than an uncaught native exception. It does not change the guest GPU memory budget and does not claim a real device out-of-memory stress test.
