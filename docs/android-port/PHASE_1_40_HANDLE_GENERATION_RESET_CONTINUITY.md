# Phase 1.40 — Guest Handle Generation Reset Continuity

## Scope

Prevent a stale numeric guest handle from becoming valid for a newly allocated
object immediately after the process synchronization runtime is reset.

## Finding

The handle table cleared all slots during reset and also rewound its global
15-bit linear-ID generation counter to one. Since the free-slot order is
reinitialized, the next object could occupy the same slot with the same
generation bits. A retained stale handle could then resolve to the new object.

## Change

- Keep the handle table's generation counter monotonic across reset.
- Leave initial generation initialization to the member initializer, so a
  newly constructed table still starts at generation one.
- Add a regression test that registers a thread, resets the runtime, registers
  another thread into the reused slot, and verifies that the old handle cannot
  resolve or identify the new thread.

## Validation boundary

The handle encoding has a finite 15-bit generation field. This change prevents
generation rewind at a runtime reset, but it does not claim that numeric handle
values can never recur after the generation space wraps during a sufficiently
long-lived runtime. Full CI and device validation remain separate gates.
