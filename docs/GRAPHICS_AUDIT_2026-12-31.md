# Graphics implementation audit — 2026-12-31

## Audited revision

- Active implementation line: `restart/rust-beta-1.102-rust-only`.
- Audited source snapshot: `78dfef0814173c95695d8f7443bb8f35cc885167`.
- Audit change branch: `android/graphics-audit-boundary`.
- Scope: Rust Maxwell command processing, GM20B shader decode/lowering, SPIR-V emission, Vulkan draw planning/execution, and the NativeActivity bring-up path.

## “Spanner CG” search

No exact `Spanner CG`, `Spanner`, or corresponding module/function name was found in the repository code search or the inspected graphics source. The audit therefore treats this as a requested label, not as an identified implementation or hardware specification. If it names a separate upstream component, its repository/specification is not present in this source tree.

## What is currently hardware-oriented

- The implementation captures B197-style Maxwell pushbuffer/method state and has a GM20B shader-program decoder. Unknown GPU methods are left unhandled rather than assigned guessed meanings; full method semantics are not implemented.
- The GM20B decoder reads an SPHv3 program image and validates the declared shader I/O. It has a deliberately narrow Vertex/Fragment instruction subset and rejects unsupported predicates, opcodes, modifiers, SPH features, and branch control flow.
- The Vulkan path translates accepted shader IR to SPIR-V and rejects unsupported shader/draw interfaces rather than silently substituting a test shader for a guest shader.
- Production guest-buffer recording uses generation/revision-qualified native Vulkan buffers. It rejects missing guest shaders on that path and does not bind the shared bring-up staging buffer.
- The optional triangle is a synthetic B197 bring-up fixture, not a Switch game draw. It is compiled only for unit tests or the explicit `bringup-diagnostics` feature. That feature is not enabled by default. The NativeActivity shell creates the fixture only when that feature is selected, uses it only as an idle visual, and does not draw it over a live guest batch that failed staging.

## Verified test-fixture leak fixed in this branch

The original active branch exposed `maxwell_gm20b_graphics::encode` unconditionally and also built a synthetic passthrough VS/FS pair during the production `abi_self_check()`. That made a fake shader fixture part of normal startup validation even though it was not a Switch game shader.

This branch moves both the instruction encoders and `build_gm20b_passthrough_program_pair()` behind `#[cfg(test)]`. The GM20B and SPIR-V production `abi_self_check()` functions now check fixed ABI constants only; neither generates, decodes, nor emits synthetic guest shaders at startup. Unit tests continue to exercise decoder, linkage, bootstrap SPIR-V, and guest SPIR-V behavior with test fixtures.

The bootstrap passthrough SPIR-V emitters, executor shader-module fields, and Vulkan module creation are also gated behind unit tests or `bringup-diagnostics`. Normal production builds do not compile or eagerly create those passthrough modules. A draw without translated guest shaders now fails with `MissingGuestShaderForDraw` in normal builds.

## Switch-fidelity gaps — not yet implemented

The Stage 0 Rust-only baseline is **not a full Switch GPU implementation**. Its explicit source-level boundaries include:

1. General Maxwell shader control flow and the wider SM53 opcode/predicate space.
2. Texture and sampler instructions, descriptor/TIC/TSC interpretation, tiled texture upload/deswizzle, and texture image lifetime.
3. Guest depth/stencil targets and complete render-target, blend, and output-state translation.
4. Complete B197 method coverage, including actual guest shader launch/program state and all methods required by game command streams.
5. End-to-end validation against real Switch shader binaries and captured game command streams on a device.

These are functional coverage gaps, not conditions that should be hidden by returning success or drawing the bootstrap triangle. Until implemented, the correct behavior is to fail closed and report the unsupported opcode/method/state.

## Older graphics feature branches

The following branches contain later shader/texture work, but are not safe to merge wholesale into the active line:

- `rust/step-4c-tex-controlflow-astc-images`: predicated ALU, structured `SSY/SYNC/BRA`, `TEX/TEXS`, and 2D texture sampling.
- `rust/step-4d-live-textures-depth-tld-txq`: further `TLD/TXQ`, texture upload/deswizzle, and depth work.
- `rust/step-5-live-textured-depth-draw-loop`: live draw-resource integration and depth state.

GitHub compare reports these branches as 75, 76, and 89 commits ahead, respectively, but **586 commits behind** the active base at the time of this audit. They have diverged substantially. Their source is useful as an implementation reference, not as a safe cherry-pick. Any port must be rebased file-by-file onto the current Rust-only APIs, then tested with real shader/command captures.

## Hardware-reference caution

The code cites the MIT-licensed Envytools GM107 decoder table as an encoding reference. Envytools describes its Maxwell ISA documentation as incomplete and distinguishes the GM107 decoder variant. That is useful evidence for instruction encodings, but it does not by itself prove complete GM20B/Switch semantics. Validate opcode fields, scheduler behavior, predication, control flow, texture formats, and B197 methods against GM20B-specific traces or independently verified Switch dumps.

Reference: https://envytools.readthedocs.io/en/latest/hw/graph/maxwell/cuda/isa.html

## Acceptance gates before calling graphics production-ready

- Maintain a corpus of real Switch VS/FS binaries and command streams; compare decoded instructions and method writes against an independently verified disassembly.
- Add differential tests for each supported opcode, predicate, scheduler/control-flow form, SPH field, texture format, and render-target state.
- Test that unsupported input never reaches Vulkan as a fabricated guest draw and that test/diagnostic fixtures are absent from normal builds.
- Complete guest resource revision/pinning/fence lifetime integration for textures, buffers, and render targets.
- Pass host tests, Rust 1.101.0 Android ARM64 compilation, Vulkan validation-layer checks where available, and sustained physical-device game tests.

## Result

The audit found production startup paths that constructed synthetic guest shaders and eagerly created bootstrap Vulkan shader modules. The audit branch removes these synthetic startup checks and confines the bootstrap path to tests or the explicit diagnostics feature. The broader GPU feature gaps above remain open; this change does not claim full Switch compatibility or physical-device validation.
