# Phase 1.42 — Guest Handle-Table Source Fidelity and Reclamation Audit

## Reference reviewed

The audit compared `GuestProcessHandleTable` with Atmosphère's Mesosphere `KHandleTable` header and implementation at the inspected upstream mirror revision `bd909f72727f9bf7808ba153a8e055ae36da281c` (2025-11-12):

- Header: https://git.niklascfw.de/OmniNX/Atmosphere/src/commit/bd909f72727f9bf7808ba153a8e055ae36da281c/libraries/libmesosphere/include/mesosphere/kern_k_handle_table.hpp
- Implementation: https://git.niklascfw.de/OmniNX/Atmosphere/src/commit/bd909f72727f9bf7808ba153a8e055ae36da281c/libraries/libmesosphere/source/kern_k_handle_table.cpp

## Findings and corrections

### 1. Initial free-list order differed

Atmosphère initializes the free-list head by walking indices upward, leaving the highest index at the head. Initial allocations therefore begin at `table_size - 1` and descend. Freeing an entry pushes that index back to the head, so the most recently freed slot is reused first.

The Android table's array-backed stack previously returned index zero first. Its reset initialization now mirrors the descending free-list order, and the regression test checks first allocation, descending allocation, and immediate reuse of the most recently freed slot.

### 2. Multi-handle acquisition was not atomic

Atmosphère's `GetMultipleObjects` validates and opens the complete list while holding one table lock. If any handle or requested type is invalid, it closes all references opened for the valid prefix and returns failure.

`getSynchronizationObjects` previously called `get()` separately for each entry. A concurrent close/reset could therefore interleave between lookups, and failure after a valid prefix left partially changed caller output. The implementation now resolves and retains the full batch under one mutex acquisition, publishes it only after the entire batch succeeds, and leaves caller output unchanged on failure. Duplicate handles remain allowed and produce duplicate references to the same object.

### 3. Object destruction could run under the table mutex

Atmosphère's `Remove` frees the entry while holding its spinlock but calls `obj->Close()` after unlocking. The Android implementation previously reset the slot's final `shared_ptr` inside the mutex. A derived destructor that re-entered the table could deadlock.

`remove()` and `reset()` now move table-owned references to local retirement storage and release them after unlocking. `get()` also copies the replacement reference while locked but assigns it to the caller after unlocking, preventing an old caller-owned reference from being destroyed under the table mutex. Re-entrant destructor tests cover all three paths.

### 4. Enum-only type checks permitted unsafe downcasts

The table previously treated `GuestSyncObjectType::Thread` or `Process` as proof that the object had the corresponding derived C++ type, then used `static_pointer_cast`. The public insertion API allows a base `GuestSyncObject` to carry either enum value, so that assumption was not enforced.

`getThread`, `getProcess`, `findThreadHandle`, `closeHandle`, and the process branch of `resetSignal` now require successful `dynamic_pointer_cast` checks before using derived fields or methods. Regression tests insert base objects tagged as Thread/Process and verify typed lookup fails without modifying caller output, while runtime close/reset paths reject or safely remove the enum-only objects.

## Preserved behavior and explicit deviations

- The 32-bit handle format remains 15 index bits, 15 nonzero linear-ID bits, and 2 reserved bits. Reserved-bit and stale-generation checks remain enforced.
- The 15-bit linear-ID allocator still wraps from its maximum nonzero value to one, as in Atmosphère.
- Phase 1.40's monotonic generation behavior across this runtime's `reset()` is retained as a deliberate host-side stale-handle safety extension. Atmosphère's `KHandleTable::Initialize` resets its generation to `MinLinearId`; this runtime reset intentionally does not, because host teardown code may retain stale numeric handles across a session reset. Fresh table instances still begin at generation one. This is a documented divergence, not claimed source identity.
- The Android table continues to use a fixed 1024-entry capacity and `std::shared_ptr` lifetime ownership. Atmosphère's table supports an initialized table size and uses `KAutoObject::Open/Close`; this port models object lifetime with shared ownership.
- This audit does not add Atmosphère's reserved-handle `Reserve/Unreserve/Register` interface or its current-process/current-thread pseudo-handle resolution. Those remain separate runtime/SVC fidelity work.

## Test coverage

- First allocation at the highest table index, then descending initial indices.
- Immediate reuse of the most recently freed index with a new generation.
- Full Phase 1.41 generation-cycle stress under the corrected first-slot order and repeated resets.
- Typed lookup rejects enum-only base objects.
- Multi-handle snapshot is all-or-nothing; duplicate handles, null input, excessive count, and zero-count input are checked.
- Re-entrant destructors verify `remove`, `reset`, and replacement `get` release old objects outside the table mutex.
- Runtime close and reset-signal dispatch safely handle base objects whose enum claims Thread/Process without the corresponding concrete class.

## Nothing Phone 3a impact

No GPU, shader, Dynarmic execution, frame pacing, or guest-memory hot path was changed. The free-list remains O(1); batch lookup takes one lock rather than one lock per handle; object retirement uses bounded local shared-reference storage. The additional stress cases run in the host-native regression suite. Physical Nothing Phone 3a testing remains a separate gate.
