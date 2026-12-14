# Phase 1.59 — Repeated process restart and resource reclamation stress

## Scope

Phase 1.58 proved that a scheduler can detect one executor session reset and reject stale queued work when numeric thread IDs are reused. This phase repeats the lifecycle transition under mixed scheduler backlog and checks that the old session's handles and fixture-owned thread resources are reclaimed on every cycle.

## Changes

- Extended the lifecycle stress executor with a deterministic reset path that follows the production teardown ordering at the fixture level: release thread-side resources and process sync objects before destroying the session/address space.
- Added test-only transient resume and reap failure injection so deferred scheduler queues can coexist at reset time.
- Fixed a deferred-cleanup edge case: if a non-sync-aware scheduler API observes a new lifecycle generation first, it now leaves a pending sync-domain reset marker until the next API boundary that receives the external synchronization domain.
- Rejects a delayed direct wake result when it belongs to an earlier lifecycle epoch or a sync-domain reset is still pending.
- Added 96 repeated reset/recreate cycles using one long-lived scheduler and the same three numeric guest thread IDs.
- Recorded every lifecycle-fixture guest slice so the test can prove that reset boundaries and stale wake rejection do not execute old work.
- Each cycle builds a blocked/deferred synchronization wake, a failed pending reap, and a still-active ready ticket; resets the process; checks that process handles, address-space pointer, session records and simulated thread resources are empty; and then lets the scheduler observe the new generation.
- Recreates the process before passing the external sync domain back to the scheduler; a delayed wake result for a reused thread ID is rejected, and an invalid-budget non-sync-aware call must not consume the pending reset marker.
- The later sync-aware boundary clears the old mutex owner before running explicitly admitted new threads.
- Exits/reaps all three new threads, closes all handles, and checks queue/index invariants.

## Validation limits

The lifecycle stress fixture exercises session generations, scheduler queues, the cooperative sync model, the process sync runtime's handle table, and fixture-owned thread-resource accounting. It does not instantiate a live Dynarmic adapter or measure native heap/RSS across actual Android process launches. Existing executor, process-manager, processor-slot and thread-local-region tests remain separate complementary coverage.

## Device considerations

The 96-cycle stress runs in host-native CI, not in the Android guest frame loop. Generation checks remain lifecycle-boundary work; no per-slice O(N) scan, forced refresh rate, or additional guest-memory allocation is introduced.
