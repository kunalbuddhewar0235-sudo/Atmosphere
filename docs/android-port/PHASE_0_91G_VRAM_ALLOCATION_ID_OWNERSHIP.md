# Phase 0.91G — Rust-owned VRAM allocation IDs

## Purpose

Make the Rust VRAM ledger the single source of manager-scoped allocation IDs. This removes the duplicate C++ atomic counter while keeping Vulkan object ownership and destruction in C++.

## Behavior

- Allocation IDs are issued under the Rust manager mutex, so concurrent callers receive distinct IDs.
- IDs start at one; zero remains the invalid / exhausted sentinel.
- The counter uses checked increment and never wraps or reuses an ID after reaching the end of the 64-bit space.
- The allocator skips IDs already present in the ledger, including IDs inserted by the explicit tracking API.
- The C++ `VramMemoryManager` delegates ID requests through the C ABI and no longer carries a separate atomic counter.
- Existing track, pin, touch, eviction planning, fence-watermark checks and explicit forget semantics are unchanged.

## Validation

Rust regression tests cover monotonic allocation, skipping an already-live ID, concurrent uniqueness across 4,096 requests, and permanent exhaustion after issuing the maximum ID. The FFI test verifies IDs cross the C ABI as expected. Existing C++ cache admission tests continue to exercise concurrent external-allocation reservations through the wrapper.

## Ownership boundary

Rust owns VRAM ledger state and allocation identity generation. C++ continues to own `VkDevice`, `VkBuffer`, `VkImage`, `VkDeviceMemory`, all Vulkan allocation/bind/free calls, submission fences, and fence-safe destruction. This change does not claim reduced GPU memory use or improved frame rate; it is a bookkeeping and concurrency-safety refactor.
