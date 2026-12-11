# Phase 1.13 — Thread termination, reclamation and lifecycle stress

## Scope

This phase closes the lifecycle gap after Phase 1.12. It does not add a Horizon
scheduler, preemption, priority dispatch or parallel guest execution. It makes
the existing cooperative lifecycle bounded under repeated thread creation and
termination.

## Bugs found in the Phase 1.12 audit

1. **Exited session records accumulated indefinitely.** The executor retired
   per-thread JIT adapters and processor slots for ExitThread, but the
   GuestProcessSession map retained every Exited record. Since a process
   can create and terminate many threads over its lifetime while keeping
   concurrent processor usage below the fixed capacity, the record map could
   grow without bound.
2. **The backend ExplicitStop path did not retire a single thread's JIT
   resources.** runSlice() cleaned up when the complete process became
   Faulted or Stopped, but an individual ExplicitStop leaves the process
   Ready. That allowed the exited thread's adapter and processor slot to
   survive until process teardown.
3. **A valid waitable handle could be misreported after session-record
   reclamation.** Once a terminated thread's session record is removed, its
   still-open typed handle remains valid in the process sync runtime. A later
   StartThread lookup must report InvalidState, not InvalidHandle, because
   the handle is valid but its thread is no longer startable.

## Corrections

- Added an explicit GuestProcessSession::removeExitedThread transition. It
  removes only an Exited record while the process is Ready; it cannot remove
  live, blocked, initialized or faulted threads.
- The scheduler now asks executors that support reapExitedThread to reclaim
  the record only after it has observed the terminal state. Both the
  non-service ExplicitStop path and the service-dispatched ExitThread path
  are covered. Existing lightweight scheduler test executors without this
  optional hook remain compatible.
- GuestProcessExecutor::reapExitedThread verifies terminal state, retires
  any remaining per-thread JIT/processor bookkeeping, then erases the session
  record.
- GuestProcessExecutor::runSlice now signals the exited thread's
  process-owned synchronization object and retires per-thread resources when
  a backend ExplicitStop leaves the process Ready. The scheduler drains those
  completion notifications at that same slice boundary, so a blocked waiter
  does not depend on another runnable thread to be scheduled. The signaled
  handle stays waitable until its final guest handle is closed. Process-wide
  fault/stop cleanup remains unchanged.
- StartThread now returns InvalidState when the supplied typed thread
  handle resolves successfully but the session record has already been
  reclaimed. Stale or closed handles still return InvalidHandle.
- The independent GuestThreadSyncObject is not deleted by session-record
  reaping. It remains signaled and waitable while guest handles reference it;
  closing the last handle releases the sync-runtime object.

## Regression and stress coverage

guest_thread_lifecycle_stress_test.cpp verifies:

- A thread waiting on a target thread handle is resumed when the target exits.
- The target's session record is reclaimed without invalidating its signaled
  process handle.
- StartThread on that still-valid, terminated handle returns InvalidState.
- Closing the final thread handle releases its sync-runtime object.
- 256 repeated create/start/exit/reap cycles leave zero session records, zero
  live threads, zero ready-queue entries, zero simulated execution resources
  and zero process handles after each cycle.
- Both service-dispatched ExitThread and the scheduler's terminal
  ExplicitStop path exercise reclamation, thread-object signaling and waiter
  completion delivery without relying on a later queue-driven tick.

guest_process_session_test.cpp separately verifies that session reaping is
one-way and rejects repeated or non-terminal removal attempts.

## Verification gate

The phase is accepted only after the full Android workflow passes: Dynarmic
host smoke tests, GLSL/SPIR-V generation, all host-native C++ regression tests,
Android unit tests, lint, native ARM64 APK build and verification, isolated
Dynarmic ARM64 smoke APK build/verification, and artifact uploads.

Passing these tests validates the bounded cooperative lifecycle model only.
It does not demonstrate Horizon kernel scheduler equivalence, priority
scheduling, affinity enforcement, preemption, TLS construction, multi-core
guest execution or commercial game compatibility.
