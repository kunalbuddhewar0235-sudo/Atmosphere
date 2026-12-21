# Maxwell shader ISA evidence register

Updated: 2026-12-21

## Scope

This register records public, reproducible evidence relevant to the Rust Maxwell shader frontend. It is not a decoder specification and does not authorize enabling the Switch GM20B profile.

## Public Switch-specific evidence

- Nintendo Switch Brew, **GPU Shaders**: https://www.switchbrew.org/wiki/GPU_Shaders
  - Describes a 0x50-byte graphics Shader Program Header and code beginning at byte 0x50; compute kernels begin at byte zero.
  - Describes 64-bit instruction words and a scheduler word every fourth stream slot.
  - Recommends `nvdisasm -b SM53` for Switch shader disassembly and `envydis -m gm107` for Maxwell raw encoding inspection.
  - This is useful Switch-specific architecture and tool guidance, but it is not a checked-in golden-vector corpus and does not independently prove every opcode mask or semantic detail.

## Public Maxwell encoding evidence

- envytools, MIT-licensed `envydis/gm107.c`: https://github.com/envytools/envytools/blob/master/envydis/gm107.c
  - The Phase 3.54 FADD mask/value table was transcribed from its Maxwell SM50 `tabroot` entries.
  - The current implementation preserves raw words and classifies only the four reference encoding families.
  - An SM50 table match must not be treated as proof of Switch GM20B behavior without Switch-specific vectors and semantic corroboration.

## Corroborating implementation reference (not normative)

- NeXo2-emu GPU shader notes: https://github.com/NeXoNetwork/NeXo2-emu/blob/main/docs/07-nexo-internals/gpu-shaders.md
  - Explicitly describes its target as Switch GM20B / SM5.3 and documents FADD register, constant-buffer, immediate and 32-bit immediate forms, common destination/source/predicate fields, and the non-predicated control-flow exception.
  - This is a secondary implementation description, not a hardware specification. Do not copy implementation code or treat its prose alone as a complete semantic oracle.

## Acceptance gate before enabling SwitchGm20b

For each instruction family, require:
1. An authoritative or independently corroborated encoding source for the Switch GM20B / SM53 profile.
2. Multiple deterministic raw-word vectors covering opcode discriminator, every operand form, predicate and negation, modifiers, condition-code effects, and reserved/unknown encodings.
3. Independently derived expected field values and instruction effects; record source provenance for each vector.
4. Differential agreement with a second disassembler or independently generated assembler vectors where available.
5. Rust tests for mask overlap, malformed/unknown words, exact source-coordinate preservation, and semantic lowering.
6. Fail-closed behavior for any field or behavior not established by evidence.

Until those gates are met, `MaxwellShaderIsaProfile::SwitchGm20b` must continue returning `UnsupportedProfile`. No actual game shader compatibility is implied.

## Current implementation status

- Phases 3.50–3.55 provide typed IR, bounded program reading, scheduler-filtered instruction words, decoder integration, SM50-reference FADD family recognition, and explicit profile gating.
- The current FADD unmasked-bit test verifies that the classifier ignores bits outside its opcode mask. It does **not** establish that all such bits are valid operands or modifiers.
- No Switch GM20B FADD semantic decoder, SPIR-V output, Vulkan guest shader execution, or physical-device shader test is claimed.

## Next engineering step

Build a provenance-tagged Switch GM20B golden-vector fixture and a field-layout review for the smallest candidate instruction family. Do not enable profile decoding or lower the instruction to IR until the vector set and semantic behavior are independently validated.
