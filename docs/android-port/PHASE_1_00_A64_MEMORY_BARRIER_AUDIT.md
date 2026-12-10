# Phase 1.00 — A64 memory-barrier instruction-path audit

## Objective

Validate that the pinned Dynarmic A64 translator reaches its data-memory-barrier, data-synchronization-barrier and instruction-synchronization-barrier paths, and that execution continues through ISB to a post-barrier SVC. This is a single-thread instruction-path diagnostic, not a proof of the ARM memory model.

## Source findings at the pinned Dynarmic revision

Dependency: azahar-emu/dynarmic `a46601580d5512d324104f985b5f0209dc980ddc`.

- `src/dynarmic/frontend/A64/translate/impl/system.cpp` lowers DMB to `ir.DataMemoryBarrier()`, DSB to `ir.DataSynchronizationBarrier()`, and ISB to `ir.InstructionSynchronizationBarrier()`. The ISB path advances PC by four and returns to dispatch.
- `src/dynarmic/backend/arm64/emit_arm64_a64.cpp` emits `DMB SY` for A64DataMemoryBarrier and `DSB SY` for A64DataSynchronizationBarrier. ISB invokes the configured callback when `hook_isb` is enabled.
- `src/dynarmic/backend/x64/a64_emit_x64.cpp` emits `MFENCE` for DMB and `MFENCE` plus `LFENCE` for DSB. ISB invokes the configured callback when enabled.
- `src/dynarmic/interface/A64/config.h` documents the ISB callback and its `hook_isb` control. The Android adapter already sets `hook_isb = true`, but previously inherited the base no-op callback.
- Both A64 translator barrier functions ignore the decoded `CRm` option. The current native backends therefore use full-system SY barriers even when the guest requested a narrower domain or store-only option. This is conservative over-ordering, not exact option preservation.

Arm defines DMB as an ordering barrier for explicit memory accesses, DSB as waiting for required preceding accesses and maintenance operations to complete, and ISB as an instruction-stream synchronization boundary. The legal DMB/DSB options encode shareability domain and access type; mapping all of them to SY is stronger than narrower options.

## Phase 1.00 implementation

- Added an adapter-visible counter for Dynarmic's ISB callback. The callback records that the JIT reached the hook; it does not mutate guest architectural state.
- Added a host A64 smoke fixture containing STR, DMB ISH, LDR, DSB SY, ISB and SVC. It checks the memory round trip, ISB callback count and successful continuation to the SVC.
- Added the matching Android JNI diagnostic and app button.
- Bumped the Android app to version code 98, version name `0.76.21-phase1.00-a64-barrier-audit`.

## Evidence required

- CI: host Dynarmic barrier fixture, complete native regression suite, Android unit tests/lint and ARM64 APK build.
- **Device validation (10 December 2026): PASS — 10/10 checks** on the Nothing Phone 3a. DMB ISH, DSB SY, the ISB callback, post-ISB dispatch and memory round trip all passed.
- **CI validation:** unified runtime workflow #620 completed successfully for commit `c4f30c7`.

## Explicit limitations

- The fixture executes one guest thread serially. It does not demonstrate ordering between concurrent guest cores or independent observers.
- The test's store/load round trip demonstrates execution and memory callback continuity; it is not a litmus test for weak-memory outcomes.
- CRm domain/access-type options are not preserved by the current Dynarmic A64 translator; all DMB/DSB instructions use SY host barriers. Exact domain/option fidelity remains open.
- Cache maintenance, instruction/data cache coherence, TLB maintenance completion and executable-code publication are not tested here.
- No Horizon wait queues, scheduler semantics, kernel synchronization ABI or parallel guest execution are implemented.
- No Switch game compatibility is implied.

## References

- Arm, A64 DMB instruction and option encoding: https://support.arm.com/documentation/ddi0602/2022-09/Base-Instructions/DMB--Data-Memory-Barrier-
- Arm, DSB instruction and option semantics: https://support.arm.com/documentation/100069/0609/A64-General-Instructions/DSB
- Arm, memory-ordering barriers overview: https://support.arm.com/documentation/102336/0101/Data-Synchronization-Barrier?lang=en
- Pinned Dynarmic translator: `src/dynarmic/frontend/A64/translate/impl/system.cpp`
- Pinned Dynarmic AArch64 backend: `src/dynarmic/backend/arm64/emit_arm64_a64.cpp`
- Pinned Dynarmic x86-64 backend: `src/dynarmic/backend/x64/a64_emit_x64.cpp`
- Pinned Dynarmic A64 callback/config contract: `src/dynarmic/interface/A64/config.h`
