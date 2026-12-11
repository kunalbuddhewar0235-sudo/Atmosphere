# Phase 1.19 — Guest thread startup-state fidelity, TLS access, and reclamation stress

## Scope

Continue from Phase 1.18 on `android/phase-1.19-guest-thread-tls-lifetime`.
The validation uses the production `GuestProcessExecutor`, `DynarmicA64Adapter`,
and `MappedGuestAddressSpace`; it does not substitute a fake executor.

## Changes

- Enforce the lifetime of each 0x200-byte ThreadLocalRegion at the guest memory
  access boundary. A released slot is inaccessible even while a sibling keeps
  the containing 4 KiB backing page mapped.
- Keep page-level backing reuse, but require every slot touched by a guest
  read/write range to be live in the page's allocation bitmap.
- Extend the Dynarmic execution smoke suite with guest instructions that read
  `TPIDRRO_EL0`, store the thread argument into TLS, and load it back.
- Verify independent TLS values and addresses for two simultaneously live
  guest threads.
- Verify startup context fields: entry PC, stack pointer, X0 argument, cleared
  general/vector registers, PSTATE, inherited FPCR/FPSR, zero TPIDR_EL0, and
  distinct nonzero TPIDRRO_EL0.
- Verify that termination revokes access before session-record reaping, and
  that handles, adapters, processor slots, TLS slots, and session records are
  reclaimed in the expected order.
- Run 256 production create/start/execute/TLS-access/terminate/reap cycles and
  verify zeroed reuse at the same guest VA.

## Regression risks addressed

- A freed TLS slot was previously still guest-readable/writable whenever a
  sibling kept its shared page mapped. Clearing bytes alone did not revoke a
  stale pointer. The access validator now checks the slot bitmap.
- Page-level reclamation must remain correct when multiple slots share a page.
- The test asserts that each new owner sees zeroed TLS bytes and that a former
  owner cannot access the slot between release and reuse.
- Existing guest memory permissions and non-TLS mappings continue through the
  same range validator; the full native regression and Dynarmic smoke suite
  must pass.

## Explicit limitations

This phase does not claim a complete Horizon `KThread` startup trampoline,
randomized X18 CFI state, preemptive scheduling, or commercial title support.
The test validates the runtime's documented startup contract and real guest
TPIDRRO-based TLS accesses. Any further X18/exception-frame ABI work requires
separate source-backed implementation and tests.

## Acceptance

Require a green unified GitHub Actions run, including Dynarmic A64 execution
smoke, complete host-native C++ regressions, Android unit tests/lint,
ARM64 APK verification, and CPU smoke APK artifact generation.
