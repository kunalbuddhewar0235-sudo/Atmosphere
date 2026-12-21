# Peanut Atmosphere — Rust-first Switch shader translation design

**Research snapshot:** 2026-12-21  
**Target:** Nothing Phone 3a A059, Snapdragon 7s Gen 3 / Adreno 810, Android 17 / API 37, ARM64  
**Status:** Architecture and first typed-IR validation core. This is not yet a Maxwell instruction decoder or a game-ready shader compiler.

## Executive decision

Do not write one fixed shader for all Nintendo Switch games. A Switch title contains many guest vertex, tessellation, geometry, fragment and compute programs. The emulator needs a guest shader translator that converts each verified Maxwell/NVN program into a host representation, then into Vulkan SPIR-V and a driver pipeline.

Recommended stack:
1. Rust owns the guest front end and semantic IR. Decode Maxwell instruction words only from verified ISA tables and test vectors; reject unknown or ambiguous instructions.
2. Keep a project-owned typed IR between guest decoding and code generation. Model guest predicates, register/constant-buffer access, precision, texture/sampler behavior, memory effects, control flow and stage interfaces.
3. Use Naga as a candidate SPIR-V backend for the subset it can express. Do not treat its GLSL frontend as a Switch ISA decoder. Prototype direct IR construction and test resource semantics before making it the only backend.
4. Keep glslang/shaderc as bounded compatibility/reference compilers, not the center of the emulator.
5. Use SPIRV-Tools in host CI to validate emitted modules and optionally run conservative optimization passes.
6. Keep Vulkan objects and submission at the existing C++ boundary for now. Rust should produce a validated shader artifact plus explicit resource/pipeline metadata; Vulkan ownership can migrate separately after ABI tests.

Correctness comes first. Adreno-specific tuning follows only after a correct baseline is measured on the phone.

## Repository inventory: verified current code

| Path | Current role | Boundary |
|---|---|---|
| rust/peanuts-shader-tool/Cargo.toml | Build-time Rust shader utility; exact Naga version 31.0.1, features glsl-in and spv-out. | Separate crate, not linked into Android runtime core. |
| rust/peanuts-shader-tool/src/main.rs | Compiles registered GLSL fixtures, validates through Naga, verifies SPIR-V word alignment/magic/minimum header length, generates deterministic C++ headers. | Only four diagnostic shaders are registered. |
| rust/peanuts-shader-tool/README.md | Documents Naga-first processing and narrow glslang fallback. | Explicitly excludes Maxwell/NVN translation. |
| app/src/main/shaders/triangle.vert and triangle.frag | Minimal diagnostic triangle pair. | Not Switch guest code. |
| app/src/main/shaders/texture_sample.vert and texture_sample.frag | Full-screen textured-quad diagnostic pair; fragment source declares uniform sampler2D. | Not an NVN resource translator. |
| rust/peanuts-graphics-core/src/maxwell_vertex_format.rs | Rust scalar Maxwell topology and vertex-format mapping. | Vertex-input state only. |
| rust/peanuts-graphics-core/src/maxwell_shader_ir.rs | New Phase 3.50 target-neutral typed IR and structural/type validator. | Decoder, optimizer, SPIR-V emitter and Vulkan runtime integration remain future work. |

The graphics-core Cargo manifest does not currently depend on Naga, shaderc, rspirv or a Vulkan crate. Shader build orchestration is separate. The C++ draw-description path builds host-facing vertex-input metadata and computes a pipeline compatibility key; it does not implement Maxwell shader translation or claim a complete executable guest pipeline.

### Existing combined-sampler fallback

Naga 31.0.1 is the default compiler. The current fixture declares a combined sampler (uniform sampler2D). The tool falls back to glslangValidator only when both the exact Naga NotImplemented("variable qualifier") parser error occurs and the original source contains a uniform sampler declaration. It compiles the original source without rewriting it, checks the SPIR-V output and fails closed on unrelated errors.

This is suitable for the four diagnostics. It does not prove Naga cannot emit every SPIR-V combined-image-sampler form from its own IR; that requires a focused backend test. Do not remove this fallback until the same Vulkan descriptor contract is proven.

## Rust shader ecosystem comparison

| Project/crate | What it actually does | Fit here |
|---|---|---|
| Naga | Rust shader IR and translators; documented SPIR-V input/output, WGSL, and GLSL frontend with Vulkan GLSL semantics. | Best first backend candidate for a supported IR subset and existing diagnostics. Not a Maxwell decoder. |
| shaderc-rs / shaderc-sys | Rust bindings to native shaderc; compiles GLSL/HLSL to SPIR-V and assembles SPIR-V text. | Good reference compiler and optional generated-GLSL fallback. Not pure Rust and not a guest translator. |
| glslangValidator | Mature GLSL-to-SPIR-V command-line compiler; already used for one narrow compatibility case. | Keep for build/CI compatibility, not synchronous per-draw runtime compilation. |
| rspirv / spirv | Rust SPIR-V grammar, parser/data representation and builder; project documents SPIR-V 1.5 support, with higher-level structured representation still evolving. | Candidate low-level emitter/inspection tool if Naga cannot represent a verified operation. |
| SPIRV-Tools | Khronos assembler, parser, disassembler, validator and optimizer; primary implementation is native C++. | Strong host-CI validation and optional optimization. Avoid adding its native libraries to Android by default. |
| rust-gpu | Compiles hand-written Rust GPU shader code through a custom rustc backend to SPIR-V; special/nightly toolchain and evolving coverage. | Useful for emulator-authored utility shaders, not for translating Maxwell machine code. |
| ash | Low-level Rust Vulkan bindings. | Relevant if Vulkan ownership moves from C++; not a shader compiler. |
| Vulkano / vulkano-shaders | Higher-level Vulkan abstraction and compile-time GLSL-to-SPIR-V macro. | Not required while C++ owns Vulkan; macro does not translate guest shader instructions. |
| wgpu | Cross-platform graphics API using Naga for shader translation. | Useful Naga integration reference; replacing the existing native Vulkan renderer is a separate decision. |
| rglsl and other Naga forks | Alternative/forked GLSL frontend work. | Do not introduce a fork solely to bypass one diagnostic parser limitation. |

### Critical distinction

A shader authoring compiler (Rust-GPU, GLSL, HLSL or WGSL) compiles programs written for that compiler. A SPIR-V library validates/builds/transforms host modules. A Switch guest shader translator must decode Maxwell instructions and preserve NVN/Maxwell behavior before producing host shader code. A Vulkan binding controls the host API; it does not translate guest instructions.

## Recommended pipeline

~~~text
Guest Maxwell shader words + stage metadata + NVN state
                  |
                  v
       Rust bounded instruction decoder
       (verified opcode table, control flow)
                  |
                  v
       Rust typed guest-semantic IR
       (predicates, registers, CB loads, texture ops,
        stage IO, memory effects, precise FP behavior)
                  |
                  v
       Validation + conservative IR passes
                  |
                  v
       SPIR-V lowering/backend
       (Naga for supported operations; rspirv only
        where direct module construction is needed)
                  |
                  v
       SPIRV-Tools validation in host CI
                  |
                  v
       Rust shader artifact + reflection + cache key
                  |
                  v
       Existing C++ Vulkan pipeline/descriptor boundary
                  |
                  v
           Adreno 810 Vulkan driver
~~~

### Decoder and IR rules

Build the decoder from public ISA research, openly licensed reverse-engineering sources and independently verified test vectors. Preserve each raw instruction word and guest program counter in diagnostics. Unknown opcodes, unsupported predication, unresolved branch targets and unimplemented side effects must return explicit translation errors. Never substitute NOPs or silently skip instructions.

Yuzu's historical technical report describes the key work: Switch shaders are precompiled instruction programs; the project decoded/decompiled Maxwell instructions and investigated behavior using Nouveau/envytools material before translating them to GLSL. The lesson is to establish guest instruction semantics before optimizing or emitting host code.

The new maxwell_shader_ir.rs is a first, deliberately limited contract. It provides:
- typed scalar/vector values and SSA identifiers;
- basic blocks with explicit branch arguments;
- stage and descriptor/resource metadata;
- arithmetic, comparison, select, uniform-load, texture-sample and storage-store operations;
- checks for unique IDs, local value availability, branch argument/type agreement, descriptor uniqueness, resource kinds and operation types;
- fail-closed structural validation.

It does not yet include Maxwell opcode decoding, full register/predicate behavior, complete texture semantics, stage IO/interpolation, geometry/tessellation specifics, atomics, barriers, image formats or SPIR-V code generation. The validator cannot prove that a future decoder maps a guest opcode correctly.

### Backend choice

Start with an isolated Naga backend spike that constructs Naga IR directly from the project IR. Do not make generated GLSL fed back through Naga's GLSL frontend the guest path. Verify:
- sampled image plus sampler bindings and OpSampledImage emission;
- explicit LOD, bias and gradients;
- integer/float texture formats and conversions;
- interpolation and fragment built-ins;
- subgroup operations and required SPIR-V capabilities;
- storage images/buffers, atomics and memory barriers;
- structured control flow and block parameters.

For operations Naga cannot represent faithfully, either extend lowering in a controlled way or use a narrowly scoped rspirv emitter. Do not approximate unsupported operations. shaderc-rs is a useful independent reference when the IR is intentionally rendered as GLSL, but it brings a native compiler dependency.

## Adreno 810 / Android policy

1. Query actual Vulkan physical-device properties, features, extensions, subgroup properties, format support and driver UUID on the phone. Do not infer optional capabilities from the GPU name alone.
2. Emit conservative SPIR-V for the verified Vulkan target environment. Gate subgroup, 16-bit arithmetic/storage, descriptor indexing, sparse and other optional features on queried support.
3. Preserve guest floating-point width, rounding, denormal, NaN, signed-zero, saturation and conversion behavior. Do not globally replace F32 with F16/mediump or enable fast-math without differential tests.
4. Avoid unnecessary attachment stores/resolves and external-memory traffic. Mobile tile-based Vulkan guidance emphasizes on-chip transient data and correct load/store intent. These are renderer choices, not permission to change guest results.
5. Move compilation off the frame-critical thread where possible. Measure queue wait, compile time, pipeline creation time and cache hits.
6. Use separate cache identities:
   - decoded IR: guest code bytes, stage, decoder revision and guest execution mode;
   - host shader/pipeline: guest-code hash, IR revision, specialization/constant-buffer layout, descriptor mapping, SPIR-V target/capabilities, Vulkan vendor/device/driver UUID and relevant pipeline state.
7. Bound cache memory, record bytes/evictions and persist in batched versioned writes. Driver pipeline-cache blobs are device/driver-specific and disposable.
8. Preserve project constraints: native guest resolution and frame cadence; no frame generation or FPS unlocking. Performance claims require sustained on-device testing.

## Validation plan

- Decoder: golden tests per instruction form, including word, operands, flags, predication, PC advance and side effects; unknown encodings fail.
- IR: malformed CFGs, branch mismatch, duplicate IDs, undefined uses, duplicate resources, invalid types and unsupported stage features.
- Numerics: exact integer cases; FP edge cases for F16/F32, NaNs, infinities, signed zero, denormals and rounding.
- Texture: dimensionality, normalized/integer coordinates, LOD/bias/gradients, compare sampling, layer handling, wrap/filter modes and format conversions.
- SPIR-V: run spirv-val in CI; inspect descriptors, decorations, execution modes, capabilities and entry points.
- Differential: compare supported IR against a CPU reference with synthetic homebrew/test shaders and deterministic textures.
- Build: host Rust tests, static library, Android ARM64 cross-build, full APK packaging, ELF/NativeActivity checks and migration-readiness.
- Device: measure actual capability set, compile/render time, cache hits, GPU time, frame-time percentiles, memory and thermal behavior over sustained sessions.

## Phased implementation roadmap

| Phase | Deliverable | Acceptance gate |
|---|---|---|
| 3.50 | Typed Rust shader IR and validator (this PR). | Rust tests and existing host/Android CI pass. |
| 3.51 | Opaque graphics SPH handling plus bounded, zero-copy 64-bit stream reader. | Graphics/compute offsets, scheduler slots, alignment, size limits and malformed inputs tested. |
| 3.52 | Zero-copy extraction of non-scheduler instruction words with original stream coordinates. | Scheduler filtering, exact indices/offsets, compute/graphics paths and iterator bounds tested. |
| 3.53 | First verified Maxwell instruction semantic subset and CFG construction. | Per-opcode golden tests; unknown opcodes never ignored. |
| 3.53 | Constant-buffer/register/predicate semantics. | Exact address, width and condition behavior. |
| 3.54 | Texture/sampler operations and resource reflection. | Deterministic texture/LOD test matrix. |
| 3.55 | Stage IO, interpolation, exports, discard and memory side effects. | Stage-specific semantics/interface tests. |
| 3.56 | Naga backend spike; rspirv only where required. | SPIR-V validation and descriptor/precision tests. |
| 3.57 | Two-level shader/pipeline cache and async compile path. | Cache-key/eviction tests and profiler traces. |
| 3.58 | Adreno profiling and conservative tuning. | Sustained physical-device measurements, no correctness regressions. |


## Phase 3.51 implementation boundary

The public Switch GPU shader reference documents a 0x50-byte Shader Program Header for graphics pipeline stages, with code beginning immediately after that header; compute kernels have no such header and begin with code. It also documents 64-bit words and a scheduler word every fourth stream slot. The first Rust reader therefore keeps the graphics header opaque, starts compute at byte zero, and classifies stream slots 0, 4, 8, ... as scheduler words. It does not interpret the scheduler payload or any opcode.

The reader is a borrowed view: it performs no allocation and retains the exact program-image slice. The caller must already have validated and bounded the NVN/container record and pass only the declared program extent. The reader rejects truncated graphics headers, empty code, non-8-byte-aligned code, and code exceeding its one-million-word / 8 MiB ceiling. It never scans EXIT/NOP patterns or strips padding heuristically. This makes the byte-layout boundary testable without conflating it with container parsing or ISA decoding.

This milestone does not verify the SPH stage identifier against the supplied stage, parse SPH optional fields, identify a code end marker, construct control flow, or translate guest instructions. Those remain separate tasks and must be backed by format evidence and golden vectors before implementation.

## Research references

- Naga docs and supported endpoints: https://docs.rs/crate/naga/latest
- shaderc-rs Rust bindings: https://github.com/google/shaderc-rs
- rspirv Rust SPIR-V parser/builder: https://github.com/gfx-rs/rspirv
- Khronos SPIRV-Tools: https://github.com/KhronosGroup/SPIRV-Tools
- Rust-GPU and build guide: https://github.com/Rust-GPU/rust-gpu and https://embarkstudios.github.io/rust-gpu/book/building-rust-gpu.html
- Yuzu historical Maxwell shader translation report: https://yuzu-mirror.github.io/entry/yuzu-progress-report-2018-p2/
- Ryujinx shader translation overview (secondary architecture summary): https://deepwiki.com/alula/Ryujinx/4.3-shader-translation-and-code-generation
- Vulkan tile-based rendering best practices: https://docs.vulkan.org/guide/latest/tile_based_rendering_best_practices.html
- Vulkano shader macro documentation: https://docs.rs/vulkano-shaders/latest/vulkano_shaders/

## Open questions requiring evidence

- Exact NVN container-to-stage code-extent acquisition and the interpretation of optional SPH fields remain unimplemented; this phase accepts only an exact bounded program-image slice supplied by a validated caller.
- Supported opcode families and side effects, including predication, branch/flow semantics, constant buffers, texture instructions and system registers.
- Observable guest FP modes that must be modeled for the supported NVN profile.
- Guest descriptor and sampler mapping, including array/cube/depth/integer/sparse behavior.
- Actual Adreno 810 Vulkan limits/features/extensions/driver UUID and driver compilation behavior from the phone.
- Whether the supported operation subset maps cleanly to Naga IR/SPIR-V or requires a dedicated rspirv emitter.

No proprietary firmware, encryption keys, ROMs or game shader binaries are included or required by this design.


## Phase 3.52 implementation boundary

Phase 3.52 adds `maxwell_shader_instruction.rs`, a zero-copy iterator layered over the bounded Phase 3.51 program view. It excludes stream slots already classified as scheduler words and yields each remaining raw 64-bit word with a dense instruction index, its original stream slot, and its byte offset from the complete stage-program image. Graphics offsets include the opaque 0x50-byte header; compute offsets begin at byte zero.

This is stream extraction, not instruction decoding. The iterator does not interpret opcodes, operands, predicates, branches, register effects, or scheduler payloads; it makes no claim about scheduler-to-instruction association. The full raw-word iterator remains available for future scheduling analysis. Tests cover graphics and compute coordinates, scheduler-only streams, exact iterator lengths, and fused exhaustion. The first semantic opcode subset is moved to Phase 3.53 so its encodings can be backed by independently verified golden vectors rather than guessed.


## Phase 3.54 — bounded Maxwell FADD-family recognition

Phase 3.54 adds `maxwell_shader_opcode.rs`, a Rust-only, table-driven recognizer for four FADD-family encodings recorded in the Maxwell SM50 `tabroot` table in [envytools/envytools `envydis/gm107.c`](https://github.com/envytools/envytools/blob/master/envydis/gm107.c) (the FADD entries at source lines 2006, 2080, 2126 and 2167). The upstream file carries the MIT license; the project records the source and transcribes only mask/value facts, not its implementation.

Recognized forms are:
- register source 2: `0x5c58000000000000 / 0xfff8000000000000`;
- constant-buffer source 2: `0x4c58000000000000 / 0xfff8000000000000`;
- encoded 20-bit floating immediate source 2: `0x3858000000000000 / 0xfef8000000000000`;
- 32-bit floating immediate source 2: `0x0800000000000000 / 0xfc00000000000000`.

The recognizer preserves the complete raw instruction and source coordinates. It rejects unknown words, detects overlapping table entries, and has regression coverage for all four forms, unmasked-bit variation, masked near misses, scheduler filtering and source-offset preservation.

**Important limit:** this is opcode-family recognition only. It does not decode destination/source registers, immediate values, predicate conditions, FTZ/saturation/negation/absolute modifiers, condition-code writes, instruction side effects or floating-point behavior. It does not lower FADD into the semantic IR or SPIR-V. The table is a Maxwell SM50 reference; Switch GM20B applicability still requires Switch-specific authoritative vectors. No Switch game shader compatibility or device result is claimed.


## Phase 3.55 — explicit Maxwell ISA profile guard

The FADD table introduced in Phase 3.54 is derived from envytools' Maxwell SM50 reference disassembler table. A matching SM50 encoding is not, by itself, proof of Switch GM20B encoding or semantics. Phase 3.55 therefore adds an explicit `MaxwellShaderIsaProfile` parameter to the Rust opcode classifier and records the profile on successful results.

Only `MaxwellSm50Reference` currently permits classification. Requests for `SwitchGm20b` return `UnsupportedProfile` while preserving the raw instruction and its guest coordinates. This is an intentional fail-closed guard: no Switch shader is decoded or accepted using an unverified SM50 assumption.

This phase does not add operand extraction, FADD semantics, CFG construction, IR lowering, SPIR-V emission, game compatibility or device validation. The next semantic-decoder phase requires independently sourced Switch GM20B golden vectors for opcode masks, operand fields, predicate behavior, modifiers, rounding/FTZ, saturation and condition-code effects before those rules are enabled.


## Phase 3.57 — typed FADD operand extraction (Maxwell SM50 reference only)

Phase 3.57 adds `maxwell_shader_operand.rs`, which consumes a successfully classified FADD instruction and extracts typed destination/source registers, the source-2 encoding payload, predicate selector/polarity, source modifiers and the control fields described by the GM107 reference table. It rechecks the opcode discriminator before reading fields and retains the complete `MaxwellShaderInstructionWord`, including dense instruction index, original stream slot, program byte offset and raw 64-bit word.

The extraction is based on the publicly available [MIT-licensed envytools `envydis/gm107.c`](https://github.com/envytools/envytools/blob/master/envydis/gm107.c):
- `REG_00`, `REG_08` and `REG_20` are 8-bit register fields at bit offsets 0, 8 and 20 (source lines 203–221).
- The instruction predicate uses selector bits 16–18 and inversion bit 19 (`PRED16` and `tabpred`, lines 368–412). The Rust structure preserves the selector and inversion as encoded, including selector 7; special true/false semantics are not folded into an execution result.
- The register source-2 form reads the 8-bit field at bit 20.
- The constant-buffer source-2 form reads a 5-bit buffer index at bit 34 and a signed 14-bit offset at bit 20, scaled by four bytes (`C34_RZ_O14_20`, lines 301–310 and FADD entry at line 2080).
- The 20-bit immediate is assembled from bits 20–38 plus bit 56 (`F20_20`, lines 256 and 292; FADD entry at line 2126). Its encoded payload is retained as an integer; no speculative conversion to a host float is performed.
- The 32-bit immediate is the raw 32-bit field at bits 20–51 (`F32_20`, lines 249 and 293; FADD32I entry at line 2167). The exact bit pattern is retained.
- For the register, constant-buffer and 20-bit-immediate forms, the table describes rounding bits 39–40, FTZ bit 44, condition-code update bit 47, saturation bit 50, and source absolute/negate modifiers at bits 46/48 and 49/45 (`tab5cb8_2`, lines 1275–1281; FADD entries at lines 2006, 2080 and 2126).
- FADD32I uses a distinct control layout: FTZ bit 55, condition-code update bit 52, and source modifiers at bits 54/56 and 57/53. The GM107 descriptor does not list the ordinary saturation or rounding subfields for this form, so the Rust representation records those fields as absent rather than inferring values.

The enum labels for rounding follow the reference subtable's `rm`, `rp` and `rz` names; the zero encoding is represented as `Default` because the table emits no suffix for it. Immediate payloads and predicate selectors are not interpreted beyond their documented field extraction.

**Important limits:** this is a typed extraction layer for the Maxwell SM50 reference profile, not a verified Switch GM20B decoder. `SwitchGm20b` continues to fail closed in the opcode-profile guard. This phase does not execute FADD, validate IEEE-754 edge-case behavior, apply condition-code effects, implement predicate control flow, lower the operation into the project shader IR, emit SPIR-V, create Vulkan pipelines, or demonstrate commercial-game shader compatibility. Switch GM20B golden vectors and differential semantic tests are still required before this work can be enabled for Switch guest programs.

## Phase 3.58 — bounded Switch SM53 FADD/FADD32I to Vulkan SPIR-V vertical slice

Phase 3.58 is a Switch-specific, evidence-backed vertical slice for the four FADD source forms documented in the public Maxwell SM53 reference. It is not a general Maxwell decoder and does not enable unrelated shader instructions.

### Evidence and encoding facts

The implementation transcribes the documented bit fields from the SM53 FADD and FADD32I reference pages, with independent format notes from Switchbrew's GPU shader overview:

- [Switchbrew GPU shaders](https://switchbrew.org/wiki/GPU_shaders): graphics stages use a 0x50-byte shader program header, compute kernels do not; code is 64-bit words with scheduler words every fourth slot.
- [ScarletNX SM53 FADD](https://scarletnx.github.io/manual/sm53/FADD.html) and [FADD32I](https://scarletnx.github.io/manual/sm53/FADD32I.html): four bounded source forms; destination/source registers, predicate selector and inversion, constant-buffer bank/offset, split 20-bit immediate, 32-bit immediate, distinct operand modifier and FTZ fields, and SAT presence/absence.
- The page identifies the underlying encoding data as Eden's maxwell.inc. The new Rust implementation transcribes format facts only; no ScarletNX Sail, GPL-3.0 implementation, or other emulator implementation is copied into this GPL-2.0-only crate.

The four recognised patterns are register source 0x5c58 / 0xfff8, constant-buffer source 0x4c58 / 0xfff8, split immediate source 0x3858 / 0xfef8, and FADD32I 0x0800 / 0xfc00 in the upper 16 bits. All non-pattern instructions fail closed. The decoder retains the original raw word and guest coordinates.

### Implemented pipeline

1. maxwell_sm53_fadd.rs decodes the four documented encodings. It preserves the split 20-bit payload and exact 32-bit payload bits, decodes the signed 14-bit constant-buffer offset scaled by four, distinguishes predicate values P0–P6 from PT, handles RZ as a zero read/discarded write, applies the documented source absolute/negate fields, and preserves the form-specific FTZ/SAT fields.
2. A CPU reference helper executes a single decoded instruction against an injected guest-state provider. It provides deterministic tests for register, predicate, constant-buffer, immediate, FTZ and SAT paths. It is a bounded arithmetic oracle, not complete IEEE-754 exception or NaN differential validation.
3. The decoder lowers an exact compute program image containing only the recognised FADD family to typed guest-state IR. Scheduler slots are removed by the shared program reader. Any other opcode, malformed program, unsupported value type, or invalid IR aborts translation.
4. maxwell_shader_spirv.rs emits a SPIR-V 1.3 compute module for the single-block IR subset. Every FADD is decorated NoContraction. Optional software FTZ uses bit-level subnormal detection and preserves the sign of zero. SAT clamps to [0,1] and explicitly flushes NaN results to positive zero, matching the published SM53 semantic helper and NVIDIA add.sat.f32 behavior. The reference executor and emitted SPIR-V both test NaN bit patterns and clamp infinities.
5. maxwell_vulkan_shader.rs supplies a narrow, testable vkCreateShaderModule / vkDestroyShaderModule function-pointer adapter. It validates the SPIR-V header and word stream before calling the driver's Vulkan entry point. It does not own the VkDevice or loader.

### Diagnostic compute descriptor contract

The emitted shader uses descriptor set 0 and three storage buffers:

| Binding | Contents |
|---:|---|
| 0 | 256 u32 guest GPR bit patterns; RZ is synthesized as zero and is never written |
| 1 | 7 u32 predicate values; zero means false and nonzero means true; PT is synthesized |
| 2 | 32 banks of 16,384 u32 words; this backend's adapter convention places the logical signed byte-offset origin at word 8,192 within each bank |

The constant-buffer layout is an explicit adapter contract for this diagnostic backend, not a claim about the guest's physical allocation layout. The dispatch must use one workgroup with local size 1x1x1 because the current translated module executes guest FADD instructions serially against shared register state.

### Validation and strict boundaries

Host regression tests cover each encoding form, signed constant-buffer offsets, split-immediate reconstruction, predicate inversion, RZ, FTZ, SAT, scheduler filtering, IR validation and fail-closed behavior. CI runs spirv-val --target-env vulkan1.1 against the emitted binary and builds the Rust core for Android ARM64; the existing APK and NativeActivity packaging checks remain part of the pipeline.

This phase does not implement the remaining SM53 ISA, general CFG/branch lowering, graphics-stage SPH interpretation, NVN code-extent acquisition, texture/sampler/image operations, rasterization, vertex/fragment shader pipelines, Vulkan descriptor-set or pipeline creation, command submission, swapchain presentation, or Android device execution. The 154-instruction / 266-encoding SM53 reference is an ISA roadmap, not a completed implementation count. No Switch commercial-game compatibility or Nothing Phone 3a frame-rate/performance claim follows from this phase.


### Phase 3.58 control-field hardening

The FADD operand record also retains the encoding-specific control fields so that the semantic subset does not silently ignore them:
- Register, constant-buffer and 20-bit immediate forms decode the 2-bit rounding selector from bits 39–40; selector zero is the reference table's default rounding mode.
- The same forms decode `.CC` from bit 47.
- FADD32I decodes `.CC` from bit 52 and has no ordinary rounding field.
- The current reference executor and IR lowering accept only the default rounding selector and no `.CC` update. Any non-default rounding selector or `.CC` request returns an explicit unsupported-control error before changing guest state or producing shader IR.

This is an intentional compatibility boundary. Condition-code effects and alternate rounding modes must be implemented from a separate Switch-specific semantic reference and differential vectors before those controls can be enabled.


The .SAT path now includes an explicit IEEE-754 NaN test in SPIR-V (exponent all ones and non-zero fraction) and selects positive zero before committing the register. This avoids relying on ordered floating-point comparisons, which are false for NaN. CI verifies both ordinary and .SAT SPIR-V modules with spirv-val for Vulkan 1.1.
