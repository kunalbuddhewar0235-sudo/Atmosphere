Phase 1.30 — Process address-space ownership, isolation, and device memory efficiency

## Findings

Phase 1.29 associated executor-created guest threads with a manager-owned process record, but the process ID was not bound into the session that owned the guest address space. The session's unique address-space pointer therefore had an implicit owner rather than an enforceable process identity.

Terminal process cleanup retired JIT adapters and TLS slots but retained the session's complete address space until a later executor reset. The SVC dispatcher also retained callbacks capturing that address space by reference. Those callbacks were not invoked after terminal execution, but leaving them installed made the lifetime boundary less explicit.

The mapped address-space implementation charged mappings against a 4 GiB logical budget but eagerly allocated and zeroed a byte vector for every mapped byte. A large BSS/heap mapping could therefore commit physical host memory even when the guest had not touched most of it. This is wasteful on the 8 GiB Nothing Phone 3a, where Android and the renderer also need memory.

## Changes

- Bind each `GuestProcessSession` address space to exactly one non-zero process ID while the session is Created. IDs are allocated by `GuestProcessManager`; default executors share the application manager, while explicitly injected managers define separate identity domains.
- Make the binding immutable until session reset; a different process ID cannot take ownership.
- Require the executor to still own the address space before transitioning the process to Running or publishing new guest threads.
- Add PID-scoped terminal address-space release. It is permitted only for Stopped/Faulted sessions with no Running thread; inert Blocked records do not pin memory after process-wide sync teardown.
- On terminal process cleanup, terminate only the owned process, retire every JIT/processor slot, release per-thread TLS where possible, clear SVC callbacks that capture the address space, then release the complete address space.
- Keep the terminal session state and owner ID available for diagnostics after its address space has been released.
- Replace eagerly allocated region byte vectors with 4 KiB backing pages committed on first write. Uncommitted mapped pages read as zero.
- Preserve the 4 GiB per-process logical mapping ceiling; mapping 4 GiB does not allocate 4 GiB of backing memory.
- Track logical mapped bytes separately from committed backing bytes through `mappedBytes()` and `committedBytes()`.
- Precommit every page touched by a multi-page write before modifying guest bytes. If backing allocation fails, no partial guest write is published.
- Keep image/ELF mappings with supplied initial data backed immediately; anonymous BSS/heap mappings remain sparse until written.
- Add a Debug-only `-O2` native optimization for the Android app and Dynarmic targets. Keep the generic `arm64-v8a` ISA baseline rather than forcing a Cortex-A78-only target, because the Snapdragon 7s Gen 3 has heterogeneous CPU cores.

## Bugs found and corrected

- The session did not prove which process owned its address space. Added an immutable PID binding and ownership checks.
- The first release guard treated stale Blocked bookkeeping records as active memory users, which could retain a faulted process address space. Terminal release now rejects only a still-Running thread; process teardown has already discarded the blocked thread's synchronization wait.
- Terminal cleanup could leave SVC callbacks holding references to an address space after that memory was released. The dispatcher is now cleared before address-space destruction.
- Terminal cleanup previously retained the full process address space until a later reset. The process now releases it after execution resources and callbacks are retired.
- Eager vector allocation made a large, mostly untouched guest mapping consume host memory immediately. Sparse page backing removes that unnecessary commitment.
- A naive lazy-write implementation could partially modify guest bytes if page allocation failed partway through. The write path now precommits all touched pages before copying any bytes.

## Regression coverage

- Two executors map the same guest VA and retain independent values; their manager-local PID values are allowed to match.
- A session cannot be rebound to a different process ID, and a mismatched ID cannot release its address space.
- Stopping one process destroys its JIT/TLS/address space while a second process keeps reading its mapping at the same guest VA.
- A full 4 GiB logical mapping begins with zero committed backing, reads as zero without commitment, commits one 4 KiB page on a one-byte write, and returns committed backing to zero on unmap.
- Existing cross-region atomicity, permission, exclusive-store, TLS slot reuse, and guest process lifecycle tests continue to run in the full host-native suite.

## Device optimization scope

The changes reduce unnecessary guest-memory commitment and avoid Debug-build `-O0` overhead in native runtime hot paths. They do not force 90/120 FPS, upscale guest output, or change the guest's native resolution/FPS policy.

The 4 GiB figure is a logical address-space mapping limit, not a promise that 4 GiB of physical RAM is available to a game. Actual memory pressure still depends on the guest's touched pages, Vulkan resources, Android, and other applications. No physical-device performance gain is claimed until measured on the Nothing Phone 3a.

## Boundaries

This is host-side process/address-space lifetime management. It does not implement Horizon page tables, physical-page allocation, kernel process capabilities, or a verified Switch memory-layout ABI. Process IDs are manager-local in the current host model. Separate executor instances currently model separate processes; this is not yet a complete multi-process Horizon kernel.
