# Phase 1.40 — Guest Handle Generation Reset Continuity

## Scope

Prevent stale numeric guest handles from becoming valid for newly allocated
objects after runtime reset or generation exhaustion.

## Findings

- Runtime reset previously rewound the handle generation counter, allowing the
  first object in the next session to reuse an old numeric handle.
- The 15-bit generation allocator also wrapped to one during long runtimes,
  allowing a stale handle to alias a later object.

## Changes

- Track the next generation independently for each table slot.
- Preserve each slot's next generation across reset.
- Permanently retire a slot after generation 32767 instead of wrapping. Other
  slots remain available, so normal handle allocation continues without a
  global 32767-handle lifetime cap.
- Return OutOfResource when no reusable generations remain.
- Fix the reset regression test's duplicate local variable declaration.
- Add regression coverage for reset invalidation, generation exhaustion, slot
  retirement, and continued allocation from another slot.

## Device impact

The normal insertion path remains constant-time: it checks the next free slot
and advances that slot's generation. Only an exhausted slot is skipped.
The change adds one 16-bit counter per fixed handle-table slot and does not add
work to guest CPU execution or Vulkan rendering hot paths.

## Validation boundary

The 15-bit field is finite. A slot is never reused after its generation space
is exhausted, avoiding numeric handle aliasing at the cost of retiring that
slot. Full CI and physical-device validation remain separate gates.
