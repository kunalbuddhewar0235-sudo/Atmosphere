# Phase 1.41 — Handle Generation Wrap and Reclamation Stress

## Scope

Exercise the full non-zero 15-bit handle linear-ID sequence while repeatedly reclaiming the same table slot and resetting the table. Verify the reset continuity introduced in Phase 1.40 and establish the exact wrap boundary.

## Findings

- The allocator uses a global non-zero 15-bit linear ID. It advances on each inserted handle and wraps from `0x7FFF` to `1`.
- Repeated slot reuse and table reset do not themselves rewind the generation counter.
- A stale numeric handle with generation 1 stays invalid while generations 2 through `0x7FFF` are allocated, including across repeated resets.
- Once the complete 32,767-value generation cycle is consumed, the allocator returns to generation 1. If the same table index is reused, the old numeric handle value can resolve to a new object.

## Changes

- Added a native regression stress test that inserts and removes one object handle for every remaining non-zero generation value.
- Repeatedly resets the handle table during the cycle and verifies the old handle remains invalid and the expected generation continues.
- Tests the post-wrap behavior explicitly by verifying the old numeric handle resolves to a different object after the complete cycle.
- Added a source comment documenting the finite 15-bit generation boundary.

## Compatibility and safety boundary

The 32-bit handle layout dedicates 15 bits to the table index, 15 bits to the non-zero linear ID, and 2 reserved bits. There is no extra epoch field available to distinguish values after a complete linear-ID wrap. Atmosphère's `KHandleTable` allocator advances the 15-bit value and wraps it to the minimum non-zero value; this phase retains that behavior rather than introducing an incompatible permanent-exhaustion policy. See the upstream allocator's `AllocateLinearId()` implementation: https://git.niklascfw.de/OmniNX/Atmosphere/commit/484f1326516d11c91cca6d9745ca52d79a23531e.

Phase 1.40 protects against reset-induced immediate reuse. Phase 1.41 validates that protection throughout the full generation range and records the unavoidable full-cycle alias boundary. It does not claim that numeric handles are globally unique forever. A future stronger guarantee would require a changed handle ABI or an ownership protocol that prevents stale numeric handles from surviving beyond the generation lifetime.

## Nothing Phone 3a impact

No production hot-path algorithm or allocation behavior was changed. The new stress loop runs only in the host-native regression suite. Runtime handle insertion remains constant-time; no scanning or per-frame work was added. Android ARM64 build and APK validation remain CI gates, and physical-device runtime testing remains separate.
