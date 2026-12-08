# Phase 0.76 — GPU memory and Vulkan resource lifetime audit

## Scope

Audit baseline: Phase 0.75 CI-passing commit
978fc8a2c1e4b6901f6c0c958a1058a9a6eabeb1.

Reviewed the guest GPU backing store, metadata-only Tegra GPU address-space model,
mapped buffer validation and snapshot path, Maxwell command processor transaction,
Vulkan upload bridge, revision cache, lease retirement, and draw recorder. This is
not proof of Tegra page-table fidelity, GPU execution compatibility, or whole-repository
correctness.

## Findings and corrections

### P0.76-GPU-01 — draw recorder could record commands before retaining leases

**Severity:** high; potential use-after-free of a Vulkan buffer referenced by a recorded
command buffer.

The recorder appended shared_ptr leases to its report after issuing Vulkan bind/draw
commands. A vector allocation failure at that point could return via an exception while
the command buffer already referenced buffers whose leases were not retained.

**Correction:** reserve the full upper-bound lease capacity before the first Vulkan
command. If reservation fails, return a structured error without recording commands.
The lease regression now checks the reserved capacity for both indexed draw variants.

### P0.76-GPU-02 — cache accounting was updated before host-container insertion completed

**Severity:** medium; allocation failure could leave byte accounting inflated, and a
revision replacement could move the live entry before retirement storage was secured.

**Correction:** construct the resource lease under exception-safe ownership, append a
copy of the prior entry to retirement before replacing the live slot, and update
allocated-byte/miss accounting only after the container transition succeeds. Failed
host allocations return explicit errors and leave the previous live entry/accounting
intact.

### P0.76-GPU-03 — guest draw runtime allowed resolve/snapshot races

**Severity:** high; concurrent guest writes, snapshots, pushbuffer processing, or reset
could observe mismatched GPU-VA metadata and backing-store state.

The runtime owned the GPU address-space metadata and backing store but did not serialize
its public operations. Snapshot resolution and the subsequent backing read could
therefore interleave with a write or reset.

**Correction:** one runtime lifecycle mutex now serializes initialization, guest writes,
pushbuffer processing, snapshots, reset, and state accessors. Initialization uses a
non-locking rollback helper while holding the mutex, avoiding recursive locking. Host
allocation failures during backing initialization now roll back the partial runtime.
A concurrent writer/snapshot stress regression checks that snapshots never contain
mixed write patterns.

### P0.76-GPU-04 — Vulkan upload could overwrite a populated output handle

**Severity:** medium; replacing a non-empty output struct silently orphaned its
previous VkBuffer/VkDeviceMemory pair.

**Correction:** uploadGuestBuffer now rejects a non-empty output without touching
it. A host regression verifies that the existing handles and size remain unchanged.

## Reviewed invariants

- Guest GPU allocations have per-lifetime generation IDs and per-allocation content
  revisions; writes increment the revision while allocation identity remains stable.
- Guest GPU backing reads/writes validate the full requested range under the backing
  store's shared/exclusive mutex.
- GPU VA mappings validate reservation containment, allocation bounds, and overlap.
  Memory objects cannot be unregistered while mapped; reservations cannot be freed
  while mappings overlap them.
- Buffer snapshots carry allocation generation and content revision so a recycled
  guest handle is distinguishable from its previous allocation lifetime.
- Cache replacement retires old revisions rather than destroying buffers still
  referenced by submissions; collection waits for both completed submission serial
  and release of external CPU leases.
- Draw recording validates all buffer extents before recording commands and reports
  exact revision leases for fence-scoped retention.
- Maxwell command processing applies methods and builds draw descriptions against a
  candidate state; it commits register/object state only after the complete batch
  validates.

## Remaining limitations

1. The metadata GPU address-space model is not a Tegra page-table implementation. The runtime-level mutex serializes GuestDrawRuntime entry points; direct use of the lower-level metadata/backing classes still requires caller serialization.
2. GPU VA metadata and backing-store objects are not one concurrently locked
   transaction. Callers must continue to serialize map/unmap/write/snapshot operations
   until a unified lifetime/locking protocol is implemented and tested.
3. Snapshot resolution and backing-store read are separate operations. Concurrent
   unmap/re-map or allocation-handle reuse between them is not yet guarded by a
   cross-object transaction. Current guest draw runtime use remains serialized.
4. Cache raw-pointer acquisition is only safe for immediate use while the cache entry
   cannot be collected/replaced. Prefer GuestBufferLease for command recording and
   asynchronous submission lifetime.
5. The cache must be reset only after device idle and after all retained leases have
   been released. A lease outliving the cache intentionally avoids calls through a
   stale device handle; final child-object reclamation then depends on VkDevice teardown.
6. CI host tests and APK construction do not prove actual Adreno 810 device behavior,
   shader correctness, or commercial Switch game compatibility.

## Validation

Phase 0.76 requires the full host-native regression suite, Dynarmic A64 smoke test,
Android unit tests/lint, ARM64 APK build, and smoke APK archive verification. The
Vulkan device-side tests are build-verified in CI but still require execution on the
Nothing Phone 3a to establish device behavior.

## Next boundary

Next investigate a unified GPU address-space/backing-store lifetime transaction,
including generation validation across resolve-plus-snapshot, and the Vulkan device
submission/lease retirement contract. Do not claim parallel GPU mutation safety
until this is implemented and tested.
