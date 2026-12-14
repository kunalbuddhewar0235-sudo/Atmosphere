# Phase 1.73 — service dispatch scope and nested-session cycle regression

## Finding

The existing same-session reentrancy guard correctly rejects recursive dispatch. The dispatch-chain pointer was restored manually after the endpoint try/catch, which made future early-return or throwing work added to this method easier to get wrong.

## Correction

- Added a small non-allocating RAII scope for the thread-local dispatch-context chain.
- The scope restores the previous context on every C++ exit path.
- No transport framing, service command IDs, or Horizon IPC semantics are inferred.

## Regression coverage

- Session A may synchronously call session B.
- If B calls back into A while A is still dispatching, the callback returns `SessionBusy` before locking A's dispatch mutex.
- A deliberately throws after nested dispatch; its reply remains unchanged and the next request still works, proving context cleanup.
- Both sessions close cleanly after the nested and exceptional paths.

## Scope and device impact

This hardens the existing transport-neutral request/reply foundation only. The chain uses stack storage and a thread-local pointer; it adds no heap allocation, guest-memory copy, busy-spin or CPU-affinity change. It is not a HIPC/TIPC implementation.
