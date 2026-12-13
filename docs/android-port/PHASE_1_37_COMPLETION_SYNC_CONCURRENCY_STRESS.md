# Phase 1.37 — Completion synchronization concurrency and lifecycle stress

## Scope

Harden completion publication for guest synchronization waits and stress multiple guest waiters sharing completion sources. The runtime remains a serialized host-side model: calls into one `GuestProcessSyncRuntime` are made while the owning executor holds its per-executor lock. This phase does not make the runtime independently safe for arbitrary simultaneous host-thread calls.

## Bugs found and corrected

### 1. Completion reservation arithmetic could overflow

Pending wait registration previously computed:

`completions_.size() + pendingWaits_.size() + 1`

without checking the intermediate additions. A wrapped capacity could under-reserve completion storage and invalidate the guarantee that signaling or cancellation can publish a completion without allocating.

The runtime now checks against `vector::max_size()` using subtraction-based bounds before computing the required capacity. One slot remains reserved for every queued completion, every accepted pending wait, and the new wait being registered.

### 2. Object identifiers could wrap and be reused

Thread, event, process, and generic synchronization-object creation previously post-incremented the object ID without an exhaustion state. After `UINT64_MAX`, a zero ID and then previously-issued IDs could be reused, colliding with object-waiter bookkeeping.

Object IDs now use zero as an exhausted sentinel. The final valid ID may be `UINT64_MAX`; further thread/event/process/object creation fails without publishing a handle or process record. Existing objects remain usable. Runtime reset starts a fresh object-ID epoch after clearing the object and handle state.

### 3. Completion sequence identifiers could wrap

The completion sequence counter previously incremented past `UINT64_MAX`, eventually allowing an identifier to be reused. A stale acknowledgement could then match a later completion.

Sequence zero is now an exhausted sentinel and is never emitted. The last valid completion may use `UINT64_MAX`; after it is published the counter becomes zero and no further blocking wait is accepted. The admission check accounts for all existing pending waits, so every accepted wait has a unique sequence available even if all pending waits complete.

Already-signaled waits, zero-timeout results, and pending-cancellation results are evaluated before the exhaustion check. They remain immediate operations and do not consume completion IDs.

### 4. Test controls could revive exhausted counters

The deterministic object-ID and completion-sequence test hooks now only move their counters forward. Object-ID changes are accepted only on an empty runtime; completion-sequence changes are accepted only when no pending wait or queued completion can observe the change. Both refuse every change after exhaustion. Reset clears runtime-owned objects, pending work, and completions and starts fresh object-ID and completion-sequence epochs at one.

## Regression coverage

The native `guest_process_sync_runtime_test` suite adds:

- Object creation at `UINT64_MAX - 1` and `UINT64_MAX`, followed by fail-closed rejection of new thread/event/process/object creation without handle or process-record publication.
- Two pending waits consuming the final two sequence values, followed by rejection of another blocking wait.
- Publication of both `UINT64_MAX - 1` and `UINT64_MAX` without wrap or duplicate identifiers.
- Immediate success on an already-signaled object after sequence exhaustion.
- Zero-timeout completion after exhaustion, without consuming an identifier.
- Rejection of new blocking waits after exhaustion with no pending waiter/backlink left behind.
- A negative test proving the test counter cannot rewind an exhausted sequence.
- Reset behavior proving the next runtime epoch begins at sequence one.
- Out-of-order signal completion proving sequence numbers follow completion publication order rather than wait registration order.
- 128 independent guest threads waiting on one shared event, with all wait backlinks removed and completion IDs delivered once in deterministic order.

The test runs as part of the existing full host-native regression step in the unified Android workflow; no new runtime containers, handle slots, or larger handle tables are introduced.

## Device and architecture constraints

- The per-executor lock remains the host serialization boundary established in Phase 1.33. No unsupported concurrent access to one runtime instance is introduced.
- Completion sequence checks are constant-time arithmetic. No scanning or dynamic container is added to determine sequence availability.
- Completion storage remains a vector with one reserved slot per queued completion and pending wait.
- The guest handle table remains bounded at its existing 1024 slots.
- No CPU affinity, device-specific ISA, resolution override, or FPS override is added. Native guest resolution and FPS behavior remain unchanged.
- The tests are host-side correctness/stress evidence. They do not establish on-device contention latency, thermal behavior, or commercial Switch game compatibility.

## Validation gates

Phase 1.37 is complete only when the unified workflow passes the Dynarmic host tests, full native C++ regression suite (including `guest_process_sync_runtime_test`), Android unit tests and lint, and both ARM64 APK build/verification jobs. Actual Nothing Phone 3a testing remains a separate gate.
