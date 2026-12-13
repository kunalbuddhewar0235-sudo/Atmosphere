# Phase 1.39 — Process-exit completion isolation

## Goal

Verify that terminating a process cannot leave scheduler completions for its child threads queued, while external threads waiting for those children still receive the correct terminal notification.

## Lifecycle edge covered

A child thread can finish a synchronization wait and publish a completion before the scheduler consumes it. If the owning process exits during that interval, the completion is no longer resumable work: the child is being terminated with the process. The runtime must remove those child completions, discard any remaining child waits, and signal the child objects so external observers can complete normally.

## Changes

- Added a regression covering two process-owned child threads with already-published, unacknowledged wait completions.
- Added external observer threads waiting on each child thread.
- Terminated the owning process while child completions were queued.
- Verified that child completions are removed, external observer completions remain, both observers are notified exactly once, and sequence IDs are not reused after queue removal.
- Tightened the object-ID test hook so it refuses to modify the counter while either process/thread ownership index is non-empty, even if other runtime indexes were unexpectedly inconsistent.

## Validation expectations

- Full host-native C++ regression suite.
- Dynarmic A64 host execution and exclusive-monitor tests.
- Android unit tests, lint, ARM64 APK build and APK verification.
- Isolated Android ARM64 CPU smoke APK build and verification.

GitHub CI success validates host regression/build gates only. It does not establish on-device Nothing Phone 3a validation or commercial Nintendo Switch game compatibility.
