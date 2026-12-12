Phase 1.29 — Process ownership, child-thread lifecycle, and handle reclamation

## Findings

The previous sync runtime had no process-manager ownership table. A Process object existed only through its guest handle references, so closing the final handle while the process was still Created or Running could leave no runtime-owned record from which to start, terminate, or reopen the process. Process handles also had no PID lookup or manager-side open operation.

Process records and guest thread records were independently tracked. There was no owner relationship allowing process exit to terminate only that process's guest threads.

## Changes

- Added a strong process-owner map keyed by monotonically allocated, non-zero 64-bit runtime process IDs.
- Added manager-only process-record creation for `GuestProcessExecutor`, so owning a process does not consume a guest handle-table slot.
- Kept handle-backed process creation transactional: if handle insertion fails, the process-owner record is rolled back and both outputs are cleared.
- Added PID lookup from a Process handle, process-state lookup by PID, and opening a new Process handle by PID.
- Added manager-side start and termination operations by PID, which continue to work after all guest Process handles have been closed.
- Reclaim an Exited process record only after its guest handle aliases, child-thread ownership links, and process wait backlinks are gone.
- Preserve process ID generation across runtime reset so stale process-manager IDs do not resolve to newly created process records.
- Integrated the process manager into `GuestProcessExecutor`: process creation occurs with executor creation, the process transitions to Running only after loading completes, and all executor-created threads are registered under its process ID.
- Terminal executor shutdown terminates only its own process and child threads rather than globally clearing every sync-runtime thread.
- Added process-to-thread ownership registration and reverse lookup.
- Process exit cascades only to threads registered to that process. Each child is marked exited, its own pending wait is discarded, external waiters on its thread handle are notified, and the ownership edge is removed.
- Process-owned pending waits and queued completions are drained in a first pass before any child is signaled, preventing one dying child from receiving a completion from another dying child.
- Closing the final handle to an already-exited process reclaims its manager-owned record.
- Discarding a never-started child removes its process ownership edge.
- Added process-wide shutdown for all owned processes.

## Bug found and corrected during implementation

The initial child-thread shutdown loop retained an iterator into the process-to-thread map while terminating a child. Termination removes the child and may erase the now-empty owner set, invalidating that iterator. The loop now re-finds the set after each child termination, avoiding a use-after-erase. It also has a defensive stale-reverse-link fallback so an inconsistent child index cannot pin the shutdown loop indefinitely. Whole-runtime thread teardown clears any residual process/thread ownership indexes.

## Regression coverage

The native process-sync test covers:

- process record retention after the final guest handle closes while the process is not exited;
- reopening a process handle by its PID and manager-side start/exit without a guest handle;
- process ID lookup through duplicated handles;
- reclamation after exit and final handle closure;
- rollback when the handle table is full;
- PID-based termination waking a pending process waiter after every guest Process handle is closed, followed by owner reclamation;
- process-wide shutdown completing a multi-object wait exactly once;
- process ID monotonicity across reclamation and runtime reset;
- 2,048 process create/duplicate/start/exit/reclaim cycles with no handle or owner-map leak;
- child thread ownership lookup and transactional discard of an unstarted child;
- process exit discarding the child's own wait, waking an external observer once, and leaving another process's child thread alive;
- executor-level process creation/loading state transitions, child-thread registration, two-child shutdown ordering, and exactly-once wakeup of an unowned external observer;
- process-owned child threads still being terminated when their final guest thread handle was closed before process exit;
- rejection of child-thread registration to an exited process.

## Validation boundary

These are host-side runtime ownership and synchronization contracts. The generated process IDs are runtime manager identifiers, not yet proven to match Horizon's native PID allocation rules. The phase does not yet integrate ownership with the full Horizon process manager, process address-space ownership, kernel resource limits, parent/child process relationships, crash/debug state transitions, or a fully source-verified process creation SVC. It does not establish general Horizon compatibility or commercial Switch game compatibility.
