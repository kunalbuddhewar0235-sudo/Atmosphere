# Phase 0.75 — CPU and process lifecycle audit

## Scope and baseline

Audit baseline: Phase 0.74 CI-passing commit `4b4d0d75f0a1b612a6cf536e2e0a9d818b8ec7bd`.
This audit covers the A64 adapter, guest address-space implementation, process session,
process executor, processor-slot pool, SVC dispatcher, and their directly related native
regression tests. It is not a repository-wide audit and does not establish Horizon OS
compatibility.

## Findings and corrections

### P0.75-CPU-01 — processor-slot leak during thread creation

**Severity:** medium; resource exhaustion after repeated allocation failures.

The executor acquired a processor slot before constructing the Dynarmic adapter and
before inserting the adapter/processor/session records. An allocation failure or an
exception from JIT construction or unordered-map insertion could escape without
returning the slot. Failures after only some records were inserted could also leave
partial registration.

**Correction:** thread creation now rolls back inserted records and returns the slot
on every failure path. The session thread record is inserted last, after adapter and
processor bookkeeping succeeds. Duplicate processor bookkeeping is rejected.

### P0.75-CPU-02 — process creation could leave a partially initialized session

**Severity:** medium; subsequent calls could observe a Created session without its
process-wide exclusive monitor if monitor allocation or SVC registration threw.

**Correction:** process creation is now transactional. Exceptions during monitor or
core SVC-handler initialization trigger a full executor reset and return failure.

### P0.75-CPU-03 — rollback itself must not allocate

The processor-slot pool previously stored free slots in a vector that could allocate
during `release()`. That could undermine the new exception rollback path.

**Correction:** reserve the pool's maximum capacity once in its constructor, so
releasing any acquired slot within the configured capacity does not allocate.

## Reviewed behavior

- Guest address ranges reject zero-sized and overflowing mappings and validate every
  region in a multi-region transfer before copying, preventing partial reads/writes.
- Mapping overlap, permissions, mapping budget accounting, execute-only validation,
  and write-only exclusive-store permission handling were inspected.
- Compare-and-write holds the address-space exclusive mutex across validation,
  comparison, and replacement. It is atomic relative to other operations using that
  same address-space mutex.
- A64 state save/restore includes integer/vector registers, PC, SP, NZCV subset,
  FPCR/FPSR, and TPIDR_EL0/TPIDRRO_EL0.
- Fault exits preserve the fault address and callback faulting PC; unexpected JIT
  halts are terminal rather than treated as clean yields.
- The session enforces a single Running thread and preserves terminal fault state.
- SVC dispatch validates the saved SVC number/PC and thread state; unknown or blocked
  calls are not resumed as if their semantics were implemented.
- Processor IDs are released only after the per-thread JIT is destroyed.

## Known limitations — do not remove these gates

1. **Exclusive-monitor race remains.** Ordinary guest stores clear Dynarmic's global
   monitor and then write guest memory as two separate operations. An exclusive load
   may interleave between those operations if guest cores execute concurrently.
   Cooperative serialized guest slices are still required.
2. The address-space compare-write transaction does not by itself make the monitor
   reservation protocol and ordinary stores one atomic transaction.
3. Dynarmic's reservation granule behavior versus the guest-visible architectural
   reservation-granule configuration is not yet fully reconciled.
4. The process executor is synchronous bookkeeping/execution, not a Horizon scheduler.
   Blocking/wakeup, priority scheduling, full SVC ABI coverage, exception delivery,
   and process/thread kernel objects remain incomplete.
5. CI builds and host tests do not prove execution on the Nothing Phone 3a. Device
   smoke APK installation and execution remain a separate validation gate.

## Validation required for this phase

- Full host-native C++ regression suite.
- Real Dynarmic A64 host execution smoke test.
- Android unit tests, lint, ARM64 native APK build, and APK archive verification.
- Isolated ARM64 Dynarmic smoke APK build and archive verification.
- Manual review of the generated workflow result before declaring the phase complete.

## Next audit boundary

After this bounded CPU/process correction passes CI, continue with GPU memory/resource
lifetime and Vulkan bridge concurrency. Do not enable parallel guest-core execution
until the exclusive-monitor/store invalidation protocol is verified and tested.
