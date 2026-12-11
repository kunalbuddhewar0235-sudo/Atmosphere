# Phase 1.08 — guest synchronization foundation

## Purpose

Phase 1.08 adds host-testable guest synchronization primitives required before
any Horizon synchronization SVC can be dispatched. It is a new foundation layer;
it does not replace the Phase 1.06 FIFO diagnostic, register synchronization
SVCs, or claim to be a Horizon kernel implementation.

## Implemented

### Typed process-local handles

`GuestSyncFoundation` owns a process-local handle map with explicit object
types: Event, Process, Session and Thread. A waitable handle cannot be used as
a thread handle, a thread handle cannot be used as a synchronization object,
duplicate/zero handles are rejected, and closed handles stop resolving.
Wait registrations retain their resolved object IDs until completion so
closing a handle does not invalidate an already-established wait reference.

### WaitSynchronization foundation

The host model implements wait-any across an ordered handle list:
- The maximum handle count is 0x40.
- Invalid handles and non-waitable thread handles are rejected before wait
  registration.
- Already-signaled objects are checked in caller-array order and report the
  first matching index.
- A zero timeout returns immediately as TimedOut when no object is signaled.
- Positive timeouts use a deterministic virtual nanosecond clock; non-positive
  timeouts are treated as indefinite in this model.
- A successful signal unlinks the thread from every object in its wait set.
- Waiter notification is ordered by effective priority, then a deterministic
  sequence number for equal priorities.

The model's generic signaled flag is deliberately not a complete catalogue of
Horizon event/process/session signal and reset semantics.

### CancelSynchronization foundation

Thread handles are required for cancellation. A waiting thread whose current
wait is cancellable is removed from every registered object queue and made
Ready with a Cancelled result. A cancellation request against a non-cancellable
or non-waiting thread sets a pending cancellation bit. The next
WaitSynchronization call checks already-signaled objects and zero timeout
before consuming that pending cancellation, matching the order found in the
pinned Mesosphere implementation.

### Priority-aware lock arbitration

The model supports the source-defined 32-bit address-tagged mutex path:
- Guest mutex words are accessed through `GuestAddressSpace` reads and atomic
  compare-write operations; no host atomic is placed over guest memory.
- Lock addresses must be 4-byte aligned.
- An ArbitrateLock contention is represented only when the word matches the
  supplied owner handle ORed with `HandleWaitMask`.
- A thread handle resolves to a typed Thread object before it can own a wait
  chain.
- Waiters are selected by effective priority (lower numeric priority first),
  with stable sequence ordering only as the deterministic equal-priority
  tie-break used in this host model.
- Ownership transfer updates the tagged guest word in one address-space
  compare-write transaction.
- Priority inheritance is recomputed across lock-owner/waiter chains, including
  transitive donation and restoration after waiters leave.
- Cyclic wait chains are rejected as Deadlock.

This corrects a Phase 1.06 simplification: the local Phase 1.06
`CooperativeSyncDomain` used FIFO mutex queues, while the audited Mesosphere
kernel chooses the highest-priority waiter. The new foundation does not alter
or retroactively upgrade Phase 1.06's device diagnostic result.

### Atomic guest-word operations

32-bit aligned guest words have explicit load, store and compare/exchange
operations backed by `GuestAddressSpace::compareWrite`. Operations reject
misalignment, unmapped addresses and non-writable memory. Store uses a bounded
compare/exchange retry rather than a separate unprotected read/write sequence.

### Timeout and termination cleanup

- WaitSynchronization positive deadlines are handled by deterministic virtual
  time advancement.
- Timeout, cancellation and successful notification remove all registered
  object wait links.
- Terminating a blocked thread removes it from wait queues and owner chains.
- Terminating a mutex owner releases its owned lock words and transfers each
  lock to the highest-priority surviving waiter where one exists.
- Process reset removes all handles, objects, threads, wait links, mutex owners
  and virtual-time state.

## Regression coverage

`guest_sync_foundation_test.cpp` checks:
- Handle typing, duplicate/invalid handles and waitable objects.
- Wait-any index selection and multi-object unlinking.
- Signal, reset, cancellation, pending-cancel precedence and timeout.
- The 0x40 handle bound and zero-handle timed wait.
- Atomic compare/exchange success, mismatch, alignment and write-permission
  failures.
- Tagged lock-word contention and atomic ownership handoff.
- Direct priority inheritance and priority-ordered handoff.
- Deadlock-cycle rejection.
- Blocked waiter termination and mutex-owner termination/handoff.
- Complete process-local reset.

The new test is added to the Android master pipeline's host-native C++ test
stage.

## Explicitly deferred

No synchronization SVC handler is registered. In particular this phase does
not yet implement:
- `WaitProcessWideKeyAtomic` / `SignalProcessWideKey` condition-variable
  reacquisition and timeout/cancellation details.
- `WaitForAddress` / `SignalToAddress` predicate-specific 32/64-bit address
  arbiter semantics.
- Full `KSynchronizationObject` polymorphism and each object's exact signal
  lifetime semantics.
- Horizon handle pseudo-values, per-process handle capabilities, exact result
  codes, firmware-specific scheduler interaction, or kernel timer behavior.
- The production guest executor's priority scheduler or preemption.

The ABI investigation remains the source of truth for these deferred contracts.
This foundation is a deterministic host model, not Nintendo firmware
reimplementation and not commercial game compatibility.
