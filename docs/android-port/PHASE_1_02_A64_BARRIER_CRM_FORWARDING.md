# Phase 1.02 — Preserve A64 DMB/DSB CRm options through IR and AArch64 lowering

## Evidence from the pinned dependency

Dynarmic revision `a46601580d5512d324104f985b5f0209dc980ddc` originally discarded the `CRm` immediate in `TranslatorVisitor::DMB` and `TranslatorVisitor::DSB`. The corresponding A64 IR opcodes carried no arguments, so the ARM64 backend could only emit `DMB SY` and `DSB SY`.

The pinned Oaknut submodule is `merryhime/oaknut` at `94c726ce0338b054eb8cb5ea91de8fe6c19f4392`. Its `BarrierOp` enumerators use the same four-bit values as the twelve standard Arm barrier options:
- `OSHLD=1`, `OSHST=2`, `OSH=3`
- `NSHLD=5`, `NSHST=6`, `NSH=7`
- `ISHLD=9`, `ISHST=10`, `ISH=11`
- `LD=13`, `ST=14`, `SY=15`

Arm's current A64 instruction reference confirms the twelve options and records DSB `CRm=0` and `CRm=4` as SSBB and PSSBB aliases. The four non-standard values for ordinary barrier instructions are reserved. Unsupported/reserved options execute as a full-system barrier, but software must not rely on this fallback.

## Implementation

- Changed the A64 IR opcode signatures for DMB and DSB to carry a U8 operand.
- Changed the A64 IR emitter API and the translator to preserve the raw four-bit `CRm` immediate in that operand.
- Added an explicit ARM64 backend mapping for the twelve standard options to the matching Oaknut `BarrierOp` values.
- The ARM64 lowering has a defensive `SY` fallback for values outside the twelve standard option encodings. The execution audit does not treat reserved encodings as ordinary barriers.
- DSB `CRm=0` / `CRm=4` SSBB/PSSBB special speculation-barrier semantics are not independently implemented or validated in this phase.
- The x86-64 backend retains its stronger `MFENCE` / `LFENCE` lowering; it does not attempt shareability-domain precision.
- Added a host IR test that emits all sixteen possible CRm nibbles through the A64 IREmitter and checks every DMB/DSB IR operand.
- The host IR-emitter regression checks that all sixteen possible raw CRm nibble values survive in both DMB and DSB IR operands.
- Host and Android execution fixtures run the twelve architecturally defined standard options for each instruction and verify 24 post-barrier continuations.
- Bumped Android app version to code 100, `0.76.23-phase1.02-exact-barrier-crm`.

## Evidence required

- CI: the pinned Dynarmic dependency patch must apply, host IR/translator regressions must pass, and the Android ARM64 backend must compile.
- Device: run `PHASE 1.02 · RUN A64 BARRIER CRm FORWARDING AUDIT`; confirm all checks pass on the Nothing Phone 3a.
- The device fixture validates execution of the twelve standard options on Android ARM64. The host IR test separately validates raw nibble preservation for all sixteen CRm values. Neither is a concurrent-core memory-order litmus test.

## Explicit limitations

- The twelve standard option encodings are forwarded exactly by the ARM64 host backend.
- DSB SSBB/PSSBB aliases are not separately modeled and remain on the SY fallback.
- Reserved encodings are outside the execution matrix; the defensive SY fallback is not evidence of architectural reserved-encoding behavior.
- The x86-64 backend still uses stronger host fences.
- This does not validate ordering outcomes between concurrent guest cores, cache/TLB maintenance, instruction publication, Horizon synchronization or parallel guest scheduling.
- No commercial Switch game compatibility is implied.

## References

- Arm, A-profile A64 DMB encoding and option semantics: https://support.arm.com/documentation/ddi0602/2022-09/Base-Instructions/DMB--Data-Memory-Barrier-
- Arm, A64 DSB option and alias semantics: https://support.arm.com/documentation/100069/0609/A64-General-Instructions/DSB
- Arm, A64 DSB encoding and SSBB/PSSBB aliases: https://documentation-service.arm.com/static/67e40f3398aa3c3b6eea6a85#page=399
- Pinned Dynarmic: `src/dynarmic/frontend/A64/translate/impl/system.cpp`, `src/dynarmic/ir/opcodes.inc`, `src/dynarmic/backend/arm64/emit_arm64_a64.cpp`.
- Pinned Oaknut submodule: `externals/oaknut`, commit `94c726ce0338b054eb8cb5ea91de8fe6c19f4392`.
