# Phase 2.14 — snapshot Maxwell vertex-input state at each draw trigger

## Finding

Maxwell B state retained multiple draw events from one pushbuffer batch, but draw validation and Vulkan input description read vertex registers from the final batch state. If a guest changed a vertex-buffer address between two draw triggers, the earlier draw could be validated against the later address.

## Correction

- Each bounded draw event captures the 16 vertex-stream records and 32 vertex-attribute records visible at its trigger.
- Snapshots use shared immutable heap objects so copying the transactional Maxwell state does not duplicate the full fixed register arrays on the native stack.
- The draw-state validator and Vulkan input-description builder now read each event's snapshot.
- Snapshot allocation failure rejects the entire candidate batch before state is committed.

## Regression coverage

One pushbuffer batch emits two draws on the same subchannel and changes the stream base between them. The first resulting binding must retain the original GPU VA; the second must retain the updated VA. Existing mapped-range, unsupported-format, index, stale-mapping and transactional rejection tests remain in the suite.

## Bounds and scope

The existing 256-event draw ceiling remains in force. Each draw owns one bounded snapshot; no GPU address translation semantics, NVN behavior, shader translation, or hardware submission are inferred. This is still a draw-input validation stage, not a complete guest graphics path.
