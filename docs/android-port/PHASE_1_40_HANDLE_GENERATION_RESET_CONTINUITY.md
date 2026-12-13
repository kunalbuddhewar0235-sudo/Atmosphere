# Phase 1.40 — Guest Handle Generation Reset Continuity

## Scope

Prevent an immediately stale numeric guest handle from becoming valid for a
new object when the Android guest process synchronization runtime is reset.

## Finding

The handle table reset cleared all entries and rewound the 15-bit linear-ID
counter to one. Since the free-slot order is also rebuilt, the first object in
the next runtime session could reuse the same slot and generation, making a
stale numeric handle resolve to a different object.

## Changes

- Preserve the table's global next-linear-ID value across runtime reset.
- Keep the existing global 15-bit handle encoding and allocation sequence.
- Rename the new regression test's local variable so it does not collide with
  the later stale-completion test variable.
- Verify that a handle from before reset does not resolve to the newly
  registered thread in the next runtime session.

## Source-fidelity boundary

The repository's Atmosphère KHandleTable uses a global 15-bit linear ID and
wraps it after the maximum value. This phase preserves that allocation model;
it does not replace it with per-slot generations or claim that stale numeric
handles can never recur after a complete 15-bit wrap.

## Device impact

The change adds no allocation, scanning, or synchronization operation to the
handle insertion path. It preserves the existing constant-time global ID
assignment and does not alter guest CPU execution or Vulkan rendering.
Physical Nothing Phone 3a validation remains a separate gate.
