# Phase 1.10 — Process-owned synchronization handles and completion bridge

## Scope

This phase adds a process-lifetime synchronization runtime, a source-shaped
handle table, and a scheduler completion-delivery path. The executor registers
a typed thread handle for each successfully created guest thread. When a thread
exits, its own pending wait is discarded and its waitable thread object is
signaled; its handles remain valid until closed or the process table is reset.
The executor clears the process table on reset, process exit, and terminal stop.

SVC 0x18 and 0x19 remain unregistered. This phase supplies host-side object and
wait lifetimes, but guest object-creation/transfer services and the guest event
signalling ABI are not yet complete. Enabling the wait SVCs before guest code
can receive and signal the same process-owned handles would expose an
incomplete system-call surface.

## Source audit

The handle representation and ownership rules are based on these Atmosphere
sources:

- libraries/libmesosphere/include/mesosphere/kern_k_handle_table.hpp
  - Handle index occupies bits 0..14.
  - Linear ID occupies bits 15..29 and is non-zero.
  - Bits 30..31 are reserved and must be zero.
  - The process handle table has a maximum of 1024 entries.
  - GetMultipleObjects resolves each handle under the table lock, validates
    the requested object type, and opens a reference for every resolved object.
- libraries/libmesosphere/source/kern_k_handle_table.cpp
  - Add opens an object reference before publishing its encoded handle.
  - Remove invalidates/frees the slot under the table lock and closes the
    table's object reference after releasing the lock.
- libraries/libmesosphere/source/svc/kern_svc_synchronization.cpp
  - WaitSynchronization resolves all handles as synchronization objects.
  - Resolved object references are closed only after the wait call completes.
  - CancelSynchronization resolves specifically to a thread object and calls
    its wait-cancellation operation.
- libraries/libmesosphere/source/kern_k_synchronization_object.cpp
  - Wait-any notifications unlink every registration for the waiting thread,
    set the caller-order synchronized index, clear cancellability and end the
    wait exactly once.
- libraries/libmesosphere/source/kern_k_thread.cpp
  - WaitCancel cancels an active cancellable wait; otherwise it records a
    pending cancellation request for a later cancellable wait.

## Implemented

- GuestProcessHandleTable is process-owned and has a 1024-slot bound.
- Encodes handles using Atmosphere's index/linear-ID/reserved-bit layout.
- Rejects zero handles, non-zero reserved bits, empty slots, stale generations
  and incorrect object types.
- Provides typed Event, Process, Session and Thread synchronization objects.
- Supports handle duplication and closure. A pending wait retains strong
  references to the exact objects it resolved, so closing/reusing a handle
  cannot redirect an existing wait to a different object.
- The runtime registers a typed thread handle for each executor thread.
- Wait-any tracks all object links, preserves caller index order and produces
  at most one completion record per waiting guest thread.
- Cancellation completes an active wait or sets a pending cancellation bit.
- Signalling, session closure, thread termination and virtual timeout all
  create completion records through the same one-shot path.
- SessionClosed is normalized to Success, preserving the selected object index.
- The scheduler drains completions by writing the output index, placing the
  result in saved guest x0, reserving a ready-queue slot, then atomically
  transitioning the blocked session thread to Ready.
- A completion is acknowledged only after successful scheduler wake admission.
  Duplicate notifications cannot create a second completion or queue entry.
- Executor reset/process exit clears the process-owned synchronization runtime.

## Deliberate boundaries

The runtime is a serialized host-side process model, not a multi-core Horizon
kernel scheduler. It does not claim lock-free concurrent object notification.
The SVC dispatcher still does not register 0x18 or 0x19. The remaining gate is
guest-visible object creation/handle transfer and service signalling, followed
by wiring those actual guest operations into this process-owned table. The
existing event/session/process object types are internal host facilities at
this stage.

ArbitrateLock/Unlock, process-wide condition variables, WaitForAddress and
SignalToAddress remain outside this phase.

## Verification

guest_process_sync_runtime_test.cpp covers handle encoding and stale-handle
rejection, type validation, object-reference retention across handle close,
duplicated wait handles, wait-any index selection, exact-once completion,
scheduler delivery, saved result registers, cancellation and pending
cancellation ordering, timeout, session closure, thread-object signalling,
and process reset.

The full Android CI pipeline remains the release gate. A passing build validates
this host-side handle and wakeup foundation only; it does not establish full
Horizon ABI coverage or commercial game compatibility.
