# Phase 1.47 validation checklist

This checklist applies to the cooperative condition-queue reclamation change.

- [ ] Native C++ regression suite passes, including `guest_process_scheduler_test`.
- [ ] Eight condition waiters can be signaled, cancelled during mutex reacquisition, and handed off in surviving FIFO order.
- [ ] Final condition-waiter removal leaves no empty condition map entry.
- [ ] An eight-thread wait-for chain rejects a cycle and removes stale dependency edges after termination.
- [ ] Android unit tests and lint pass.
- [ ] ARM64 application APK and isolated ARM64 smoke APK build and verify.

A cancelled or skipped Actions run is not a passing validation result. Phase 1.47 is complete only after the unified runtime pipeline reports success for the final commit.