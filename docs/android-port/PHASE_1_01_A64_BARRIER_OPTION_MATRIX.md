# Phase 1.01 — A64 DMB/DSB option matrix audit

## Objective

Exercise each architecturally defined A64 DMB and DSB option through the pinned Dynarmic translator and verify that execution continues after each instruction. The matrix includes OSHLD, OSHST, OSH, NSHLD, NSHST, NSH, ISHLD, ISHST, ISH, LD, ST and SY.

## Source finding

At pinned Dynarmic revision `a46601580d5512d324104f985b5f0209dc980ddc`, `TranslatorVisitor::DMB(Imm<4> /*CRm*/)` calls `ir.DataMemoryBarrier()`, and `TranslatorVisitor::DSB(Imm<4> /*CRm*/)` calls `ir.DataSynchronizationBarrier()`. The `CRm` argument is not carried into IR. The AArch64 backend emits `DMB SY` and `DSB SY`; the x86-64 backend emits stronger fences. The current implementation therefore normalizes each supported option to a full-system barrier.

Arm defines the 12 option values as three access classes—read/write, writes-only, and reads-before / reads-and-writes-after—across full-system, outer-shareable, inner-shareable and non-shareable domains. The option matrix is grounded in the Arm A-profile A64 instruction documentation.

## Implementation

- Added a host A64 execution fixture with 12 DMB options and 12 DSB options. Each barrier is followed by an ADD to X9; the fixture validates that all 24 post-barrier instructions execute and then reaches SVC.
- Added the corresponding Android JNI diagnostic and UI button.
- Reports `exactCrmPreservation=false` and `lowering=conservative-SY-on-current-pinned-backends`.
- Bumped Android version to code 99, `0.76.22-phase1.01-barrier-option-matrix`.

## Evidence required

- **CI validation (10 December 2026): PASS** — unified runtime workflow #621 completed successfully for commit `cd37ffd`; both jobs completed with no failed steps.
- **Device validation (10 December 2026): PASS — 7/7 checks** on the Nothing Phone 3a. The app reported all 12 DMB options, all 12 DSB options, 24 post-barrier continuations and conservative SY lowering.
- **CI validation:** unified runtime workflow #621 completed successfully for commit `cd37ffd` (both jobs passed; no failed steps).

## Limitations

- This verifies decode/dispatch coverage and continuation; it does not verify the architectural ordering effect of each option against concurrent observers.
- This phase is a decode/dispatch baseline. Phase 1.02 carries CRm into IR and maps the 12 standard options to matching AArch64 BarrierOp values; unsupported/reserved values remain an SY fallback.
- Mapping every supported option to SY is stronger than narrower domains/access classes but may impose avoidable performance costs.
- No cache/TLB maintenance, Horizon synchronization, parallel guest scheduling or Switch game compatibility is implied.

## References

- Arm, A-profile A64 DMB instruction and option encodings: https://support.arm.com/documentation/ddi0602/2022-09/Base-Instructions/DMB--Data-Memory-Barrier-
- Arm, A64 DSB option semantics: https://support.arm.com/documentation/100069/0609/A64-General-Instructions/DSB
- Arm, A-profile architecture option table: https://documentation-service.arm.com/static/69aac74fe79f9a1d642aa91f?token=#page=74
- Pinned Dynarmic translator: `src/dynarmic/frontend/A64/translate/impl/system.cpp`
