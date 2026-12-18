# Phase 0.91H — Explicit VRAM ID monotonicity

## Bug found

The Rust VRAM allocator skipped IDs that were currently present in the allocation ledger, but `track(id, ...)` did not advance the allocation cursor. If a caller explicitly tracked a high ID, forgot it before the sequential allocator reached it, and then requested a new ID, that old ID could be issued again.

## Fix

When a successfully validated explicit tracking request uses an ID at or above the next sequential ID, advance the cursor to the next representable ID. Tracking `u64::MAX` permanently exhausts the ID space. This update occurs under the same manager mutex and only after argument, duplicate, and budget checks pass.

## Regression coverage

- Track ID 100, forget it, then verify the next generated ID is 101.
- Track and forget `u64::MAX`, then verify allocation remains exhausted at zero.
- Preserve the existing monotonic, concurrent uniqueness, and FFI regression tests.

## Ownership boundary

Rust remains responsible for VRAM accounting and ID generation. C++ continues to own Vulkan handles, allocation/bind/free calls, queue/fence operations, and destruction. This is an identity correctness fix, not a performance claim.
