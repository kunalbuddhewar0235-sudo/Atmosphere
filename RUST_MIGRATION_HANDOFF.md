# Current development handoff — 2026-12-21

This addendum supersedes the older point-in-time active-branch descriptions below. The older migration history is retained for provenance.

## Current repository and integration state
- Repository: kunalbuddhewar0235-sudo/Atmosphere.
- Integration branch: android/accelerated-integration-staging only; never use master.
- Verified staging HEAD: 3c383c39bca1f1387d135f9f2c1ce66ee26ecdf2 (Phase 3.57 merge).
- Phase 3.57 PR #350 merged by squash; PR validation #3693/#3694 passed; exact post-merge staging workflow #3695 passed all three jobs: Rust runtime/host+Android ARM64 validation, complete ARM64 debug APK/NativeActivity packaging, and migration-readiness report.
- Phase 3.58 combined shader vertical slice is being developed on rust/phase-3.58-sm53-fadd-spirv-vulkan, based directly on the verified staging HEAD above. No PR has been opened yet in this checkpoint.
- Current phase scope: Switch SM53 FADD/FADD32I decode, CPU reference oracle, single-block compute IR lowering, direct Rust SPIR-V 1.3 compute emission with NoContraction and optional software FTZ, Vulkan VkShaderModule loader ABI, and deterministic host regressions plus CI spirv-val validation. The decoder preserves rounding selector bits 39–40 and .CC (bit 47 / FADD32I bit 52); non-default rounding and .CC now fail closed in both the executor and IR lowering. The .SAT lowering now maps NaN results to +0 using IEEE exponent/fraction-bit checks in SPIR-V and CPU-reference tests.
- Phase 3.58 is not a full Maxwell/NVN compiler. Remaining work includes other SM53 instruction families, control-flow/CFG, graphics-stage SPH and code-extent interpretation, texture/sampler operations, graphics-stage SPIR-V, Vulkan descriptor/pipeline creation and command submission, and physical-device validation.
- The diagnostic SPIR-V ABI uses set 0/bindings 0–2 for GPRs, predicates and a padded per-bank constant-buffer word view; it dispatches one invocation and is not a performance renderer.
- Target device remains Nothing Phone 3a A059, Snapdragon 7s Gen 3 / Adreno 810, Android 17/API 37, arm64-v8a. Keep the conservative 4 GiB guest-memory ceiling, native resolution and native frame cadence; no frame generation or forced FPS. These are constraints, not verified performance results.
- Device test action remains pending; no commercial-game compatibility or native-FPS/native-resolution result is claimed.
- No proprietary keys, copyrighted firmware, or user-owned ROMs/keys/firmware are added or modified.

## Validation and next step
- Initial PR head 16e30c169e42c011f6673153afe4e12a0a2b1086 passed push workflow #3705 and PR workflow #3706, including Rust tests, SPIRV-Tools, Android ARM64 and full debug APK/NativeActivity packaging. A follow-up review identified that FADD rounding and condition-code fields must not be ignored; the current feature-branch update explicitly decodes them and rejects unsupported modes pending a fresh exact-head CI run. A subsequent review also fixed .SAT NaN-to-positive-zero behavior in the CPU reference and SPIR-V emitter; this newest commit still requires its own exact-head CI.
- Next: validate the updated PR #351 head with exact-head Rust, SPIRV-Tools, Android ARM64 and APK CI after the .SAT NaN fix; fix failures on this feature branch; merge only after required checks pass; then verify post-merge staging CI before advancing.
- Deep Research report session 6b261ef0-ff1c-83ee-8c5e-dd737627f6ca remains unverified as available; assumptions dependent on that report must remain marked.

---

# Rust-native migration handoff

Updated: 2026-12-20

## Repository and branch
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Active feature branch: `rust/phase-3.13-process-thread-session`, based directly on verified staging HEAD `065c87364eb67fda8795fbd6025250a8444ffe42`. Phase 3.13 adds the Rust-owned guest process/thread session state machine and saved AArch64 contexts. Exact-head and independent PR validation are pending. Target only `android/accelerated-integration-staging`; never use `master`.
- Integration target: `android/accelerated-integration-staging`
- Never use `master`.
- Device target: Nothing Phone 3a (A059), Snapdragon 7s Gen 3 / Adreno 810, Android 17/API 37, arm64-v8a.
- Performance targets: native panel resolution, each title's native frame cadence, no upscaling/downscaling to manufacture performance, no frame generation and no forced 90/120 FPS. These remain goals until measured on device.
- Guest memory target remains a conservative 4 GiB logical and backing ceiling.

## User's non-negotiable architecture requirement
The project target is **100% Rust: no C++ implementation and no C++ compatibility adapters retained in the finished application**. Do not add C++ code, FFI bridges to new Rust modules, C++ loader wrappers, JNI C++ adapters, or more native implementation files. Replace existing native subsystems with Rust-owned implementations and remove the old implementation once its replacement is integrated and tested.

Important current truth: the repository still contains extensive legacy C++ and a Kotlin/Java Android shell in the older application. They have not yet been removed or replaced, and therefore the whole project is not yet 100% Rust. Recent phases added and connected Rust-native package, NCA and title metadata functionality; they do not claim the full app conversion or produce the old APK.

## Latest integrated Rust milestones
All following PRs were squash-merged into `android/accelerated-integration-staging` after successful Rust-core and Android ARM64 static-library validation:

| Phase | PR | Merge commit | Rust tests |
|---|---:|---|---:|
| 2.43 — verified NCA/PFS0 to NSO guest loader | #187 | `8c1de871800fe64da461ae5c95b2236cac0a5ce5` | 177 |
| 2.44 — safe CNMT parsing and trailing SHA-256 verification from verified NCA/PFS0 | #188 | `84666b88e6c96f45e4e98923b95d122ee2937e60` | 181 |
| 2.45 — verified CNMT to package NCA metadata reconciliation | #189 | `55c29dbab01def50e4d5277046c188f9a1ad1539` | 185 |
| 2.46 — stream full NCA content SHA-256 against CNMT content hashes | #190 | `71b643f9b62a9797614b156015cf62f4695f5a97` | 189 |
| 2.47 — hash-matched NCA header, key parsing and verified PartitionFS opening | #191 | `1aadc5bbd4dbc334f2eae0cec39dccb057119ecc` | 194 |
| 2.48 — Rights-ID title-key mapping for AES-CTR NCA content | #192 | `238a98bad889d29b282bdcab3e4b70cb6e43a079` | 200 |
| 2.49 — end-to-end Program NCA to ExeFS main NSO guest mapping | #193 | `ee849c43540818b2bae336afe1b31f79c67bd4f7` | 205 |
| 2.50 — bounded NPDM parsing and retail ACID RSA-PSS authentication | #194 | `fce37096986a026018ca094141e6087ac209c714` | 212 |
| 2.51 — load and bind authenticated NPDM from verified ExeFS | — | `49e47b8a2d23bc031d7bca790ce9f52d2636cef5` | 216 |
| 2.52 — production NCA header Sign1 authentication | #199 | `014843ab2ac8d0ce0c3825f39228436910ff408c` | 239 |
| 2.53.1 — SAC wildcard and absent-FAH hardening | #223 | `805d80b1b706b5cc18163351de150982d7c3c50f` | CI green |
| 2.54 — restore and extend Rust AArch64 execution | #215 | `bf5f076d2d04cd92181940c4e989883bce9c3bc3` | CI green |
| 2.54 — apply transactional AArch64 RELA/RELR relative relocations | #220 | `8f804dee6dc25c52eb8ca46c9cfd69dc6f5ffcad` | 265 |
| 2.55 — reject reserved AArch64 sign-extending loads | #224 | `99879659c09d735a67530d6dc4619b53c0b01cd1` | 271 |
| 2.56 — gate Program NSO loading on MOD0 and relative relocations | #229 | `170a586ad1de9735a6dee6b6cdb7d17e592f320e` | 272 |
| 2.53 — authenticate owner-aware NPDM FAC/SAC policies | #216 | `c5c43f46214410c73c3a6a1f860fd335e5318372` | 284 |
| 2.59 — parse MOD0 LNY extensions and lock RELRO after relative relocations | #235 | `c2258d9e82e611c15815db57b394c102b723ab33` | 300 |
| 2.60 — route NCA section integrity through safe Rust ReadAt | #237 | `608862ed373fee62cf9068bfa2d3d5cba5ae1b82` | 301 |
| 2.61 — bounded untrusted Switch ES ticket parser | #238 | `dc8a513ff5a2365c25977ced9c5dea39ee50c5e2` | 307 |
| 2.61.1 — correct ES ticket body layout and signature endianness | #239 | `bea2c1662fdeed187133df27b127b4e6a7908bd0` | 308 |
| 2.62 — add Rust RSA-2048/4096 PKCS#1 verification for ES | #240 | `e7486524ccaac5fd9eb5df66637707c53de85b6c` | 314 |
| 2.63 — authenticate ES tickets through user-supplied RSA certificate chains | #241 | `6d43e3796d0716136beda6fd51be87266fa1a63f` | 318 |
| 2.64 — recover authenticated common ticket title keys in Rust | #242 | `6a32dd7fedbcf72e1eaddcc200b9ba969a9aa17f` | 323 |
| 2.65 — bind authenticated ticket Rights IDs into NCA loading | #243 | `ebd11107569ec5ccf5317ad5f0092b7b8a9d2c2a` | 324 |
| 2.66 — verify Program NCA Sign2 with authenticated ACID key | #245 | `9fecbc1686260c548c88ee34d7ccf791def56271` | 325 |
| 2.67 — initial TicketBody_v2 boundary clarification (superseded) | #246 | `ec2540c7fedb8de06f3fb5db8454d8c09b8ae876` | CI green |
| 2.68 — incorrect 0x2C0 ticket-body boundary (superseded) | #247 | `174cec5010034a17c8a6cfa686962f742fd19635` | CI green |
| 2.69 — AArch64 register-offset integer load/store addressing | #248 | `11198979818abe34ee8f350c7ef4e5a3bad2f493` | 328 |

| 2.70 — personalized ticket RSA-OAEP decryption using RSA 0.10 | #249 | `ed646d7c1f66e7fa1fe7fbd7e00b77d7a9d651de` | 333 |
| 2.71 — correct ES ticket signature boundary and preserve untrusted sections | pending PR | `1f3ce5e0b685a71da8ac3fba10e8dd27f0e32fdc` | 333 |
| 2.82 — bounded scalar AArch64 FMSUB S/D | #264 | `c43cbf9d3e95713c7b6c2892a9de499fbf9a7073` | 400 |
| 2.83 — bounded scalar AArch64 FNMADD S/D | #267 | `760abccffafe551b84cffddb73549d638f447937` | 409 |
| 2.84 — bounded scalar AArch64 FNMSUB S/D | #268 | `6d0ccd8204a83e530844d8d64dc20885a9b3e1c7` | 411 |
| 2.85 — bounded scalar AArch64 FSQRT S/D | #269 | `163e6521f899b33d835a63b92734fd825ad04b4a` | 419 |
| 2.86 — bounded scalar AArch64 FCMP S/D register form | #270 | `5b1a49c94947b1e4f072782242029e4a35371ca2` | 428 |
| 2.87 — bounded scalar AArch64 FCMP S/D compare with zero | #271 | `a933fc628e1ed1a4dda3e180e2fdf524c9b25d11` | 431 |
| 2.88 — bounded scalar AArch64 FCSEL S/D | #274 | `baec882e2da8ac245d63cb97293e6b5a3708c460` | 433 |
| 2.89 — bounded scalar AArch64 FMOV immediate S/D | #275 | `d4fe390058730398daa7f743cde615dcd6e245e5` | 437 |
| 2.90 — scalar AArch64 FCMP/FCMPE NaN and infinity semantics | #277 | `a4183e97a1c8bf0ae0d84b92cc4ac8e2778cb6f3` | 441 |
| 2.91 — scalar AArch64 FMAX/FMIN S/D | #279 | `e7a674db1f3381a550d25fead9c20e972d1c7a77` | 447 |
| 2.92 — scalar AArch64 SCVTF/UCVTF S/D | #280 | `9a20d5a58c3d0ab4bbcdfad68bdaed52c1c7cb20` | 453 |
| 2.93 — scalar AArch64 SCVTF/UCVTF FPCR rounding modes | #281 | `06f30995b1efde018817f7ad1c856993e1500afa` | 455 |
| 2.94 — scalar AArch64 FCVTZS/FCVTZU S/D to W/X | #282 | `e6b47270dca9ef8284caad64cbf147371b0405b1` | 460 |
| 2.95 — scalar AArch64 FCVTNS/FCVTNU S/D to W/X | #283 | `d6e17606b98ad732dad00002bf9cecf47a9253e7` | 462 |
| 2.96 — scalar AArch64 FCVTAS/FCVTAU S/D to W/X | #284 | `5ec3fd1dc9e34489db6ee84f76041bda023aa4e9` | 464 |
| 2.97 — scalar AArch64 FCVTPS/FCVTPU/FCVTMS/FCVTMU S/D to W/X | #285 | `c56cd27ebd8a60c31412d7c6d852a80bf3062bd8` | 466 |
| 2.98 — scalar AArch64 FRINTN/A/P/M/Z/I/X S/D | #286 | `a99a5b2d3245a6d4ae46f42559a3210313650c3d` | 470 |
| 2.99 — scalar AArch64 FMAXNM/FMINNM S/D | #287 | `cd9580a0086656fe352fd7b1a79b59240e962b98` | 473 |
| 3.00 — scalar AArch64 FCVT S/D precision conversion | #288 | `e241bbd492ea544fc3ceaa886428369a34ff1bd9` | 479 |
| 3.01 — AdvSIMD integer vector ADD/SUB | #289 | `6cf098fad5dff04caad5083392b537dc74a1a013` | 482 |
| 3.02 — AdvSIMD integer logical AND/ORR/EOR | #290 | `cb2c9025e9b17f72549830d5eed7e91971841b02` | 484 |

### Completed implementation details
- The Phase 2.43 NSO loader accepts an internally integrity-checked NCA filesystem data view, finds a bounded PFS0 entry, parses NSO and transactionally maps it into Rust guest memory. A fixture bug was corrected: the NCA filesystem master hash is written at header bytes `0x08..0x28`, not `0x00..0x20`.
- Phase 2.44 added safe, owned Rust CNMT parsing and trailing-digest verification. CNMT metadata is exposed through a `VerifiedCnmt` type that production callers cannot fabricate.
- Phase 2.45 matches CNMT content IDs and declared sizes against canonical lowercase `.nca` filenames in PFS0 and returns bounded entry views without copying large NCA payloads.
- Phase 2.46 streams every byte of a referenced NCA through the incremental SHA-256 implementation using a reusable 256 KiB buffer (hard maximum 1 MiB). It rejects hash mismatches and sources that change while being read. A hash match proves consistency with the CNMT record only; it does not authenticate the NCA/CNMT signatures or decrypt content.
- Phase 2.59 parses MOD0 LNY0 (GOT), LNY1 (RELRO) and optional LNY2 version metadata with signed MOD0-relative offsets. GOT/RELRO must be contained in the NSO data segment; RELRO is additionally page-aligned. The transactional NSO mapper applies supported RELA/RELR relative relocations first, then makes LNY1 RELRO read-only and locks the permission range. Permission/protection failures roll back the NSO mappings. LNY2 currently accepts version 1 with a zero reserved word; unsupported versions and malformed extension pairs fail closed.
- Phase 2.47 added zeroizing Rust-owned key wrappers, decrypted NCA header parsing, supported PartitionFS section opening, and scoped integrity-verified data reads. It does not verify NCA RSA Sign1 authenticity.
- Phase 2.48 added explicit user-supplied Rights-ID title-key resolution for AES-CTR content. Phases 2.61/2.61.1 added a bounded, untrusted ES ticket metadata parser. Its wire layout is fixed at a 0x180-byte TicketBody_v2; signature IDs are BE32, body integers are little-endian, format version is byte 2, title-key mode is AES128_CBC or RSA2048, and common_key_id is distinct from master-key revision. Ticket signature/certificate-chain verification, titlekek derivation, AES title-key decryption and personalized RSA unwrap remain incomplete. Parsed tickets are not trusted capabilities and are not connected to production NCA key lookup.
- Phase 2.49 connects the CNMT-selected Program record through package identity checks and NCA content hashing to ExeFS `main`, NSO hash validation and transactional guest-memory mapping with W^X permissions.
- Phase 2.50 ports bounded META/ACI0/ACID parsing, KernelFlags validation, thread-affinity extraction and retail ACID RSA-2048/PSS/SHA-256 authentication using fixed-width Rust arithmetic. The opaque `AuthenticatedNpdmMetadata` cannot be caller-fabricated. This authenticates ACID metadata and constrains ACI0; it does not authenticate the containing NCA or ticket.
- Phase 2.51 reads bounded `main.npdm` from the same verified ExeFS as the program NSO, authenticates ACID against the retail roots, binds ACI0 program ID to the decrypted program-NCA header, then transactionally maps NSO and returns authenticated NPDM metadata. It did not authenticate the containing NCA Sign1 or Sign2.
- Phase 2.52 ports the production NCA header Sign1 verifier to Rust, using the two generation-indexed RSA-2048/PSS/SHA-256 production moduli. The strict `with_authenticated_nca_filesystem` APIs require Sign1 before section data is exposed. Host CI passed 239 Rust tests and the Android ARM64 static-library checks. The test-only valid NCA layout vector uses a separate test key; no real production-signed NCA sample is yet in the test corpus. Sign2, ES certificate-chain and ticket authentication, titlekek derivation and CNMT/title-key provenance remain incomplete.

## Current production title-loading path

The production Program NCA path now enforces the following sequence:

1. Select the Program record from digest-verified CNMT, reconcile it with the package catalog, and stream-verify the NCA content hash.
2. Open the NCA filesystem only through the production NCA Sign1-authenticated API. Rights-ID content may use either an explicit user-supplied `title.keys` mapping or the Phase 2.65 authenticated common-ticket API, which verifies the ES certificate chain/ticket and matches all 16 Rights-ID bytes before title-key recovery.
3. Verify the selected PartitionFS integrity tree before exposing ExeFS/PFS0 data.
4. For the authenticated-NPDM path, parse `main.npdm`, verify ACID RSA-2048/PSS/SHA-256 **before** parsing thread affinity, KAC, FAC, SAC or ACI0 policy bytes, then bind ACI0.program_id to the decrypted Program NCA header.
5. Discover and validate MOD0 from the mapped NSO, parse bounded ELF64 dynamic/RELA/RELR metadata, and apply supported symbol-free `R_AARCH64_RELATIVE` entries from RELA and RELR transactionally before returning the production Program module.

The public Program title-loader entry points require NCA Sign1 by default. Integrity-only loader routines are restricted to crate-private diagnostic/test paths; they are not production launch entry points. NSO mapping and the supported relative relocations share a rollback transaction, so invalid MOD0 or relocation metadata does not leave partially mapped executable pages.

The current integrated NPDM trust-policy layers are:
- ACID FAC / ACI0 FAH filesystem flag intersection with retail Debug masking and explicit zero-rights behavior when FAC or FAH is absent.
- Bounded content-owner ID lists and save-data-owner read/write accessibility, filtered through the signed ACI0 owner lists or inclusive owner-ID ranges. Duplicate IDs, malformed extents, overlapping tables, reserved fields, unsupported versions and malformed padding are rejected.
- ACI0 SAC service requests checked against the signed ACID SAC restrictions. Byte-exact service names are limited to eight bytes; internal, leading, trailing, repeated and multiple wildcards use fixed 9-state dynamic programming; the parser caps entries at 1,024 and ACI0 SAC bytes at 0x200.
- ACID FAC/SAC/KAC extents remain inside the signed-message boundary. Policy decoding happens only after ACID signature verification.
- The result remains opaque in `AuthenticatedNpdmMetadata`, with compatibility projections plus richer `FsAccessControlPolicy` and `ServiceAccessEntry` accessors.

These are authenticated policy metadata, not yet live runtime enforcement. Owner-level FAC decisions are not currently wired into a running Horizon filesystem dispatcher, and SAC authorization is not yet connected to a live service/session manager. The loader still does not create a running Horizon process.

## Program image loading and relocation

PR #210 integrated bounded MOD0 and ELF64 dynamic metadata parsing. PR #220 added transactional AArch64 relative relocation application, and PR #229 connected those operations to both production Sign1-gated Program title-loading paths. The loader validates module image ranges and writable relocation targets, rejects duplicate or unsupported relocation targets, and rolls back the mapping on failure.

Only symbol-free `R_AARCH64_RELATIVE` records from RELA and RELR are currently applied. `R_AARCH64_ABS64`, `GLOB_DAT` and `JUMP_SLOT` records are not resolved/applied; imported-library loading, symbol/version lookup, PLT/GOT population, TLS, process arguments, entry-point startup, service startup and Horizon process creation remain outstanding.

Remaining program-process work includes Sign2/ticket authentication, CNMT/title-key provenance, the remaining imported-symbol relocation families, TLS, process arguments, process creation, service startup and Horizon scheduling.

## Current AArch64 CPU implementation batch
The Rust CPU interpreter now includes the integrated integer/control-flow and memory-instruction foundation without C++ or native CPU/JIT dependencies:
- MOVN/MOVZ/MOVK, ADD/SUB immediate and shifted-register, AND/ORR/EOR/ANDS shifted-register, and NZCV updates.
- B/BL, B.cond, CBZ/CBNZ, TBZ/TBNZ, BR/BLR/RET and ADR/ADRP.
- LDR literal W/X and LDRSW; GPR LDP/STP W/X with scaled offsets, pre-index and post-index; LDPSW pair loads.
- LDUR/STUR, signed and unsigned byte/halfword/word/doubleword loads/stores with unscaled, pre-index and post-index addressing.
- CSEL/CSINC/CSINV/CSNEG and fail-closed handling of unsupported SIMD, unprivileged, non-temporal and reserved variants.
- Regression tests verify effective addresses, writeback timing, signed offsets, register widths and conditional paths.
- Phase 2.55 rejects the reserved unscaled 64-bit sign-extending load form (size=8, opc=2), tests valid LDRSB/LDRSH/LDRSW destination widths, verifies exact PRFUM fail-closed behavior, and checks post-index STP/LDP writeback.

This remains a partial AArch64 interpreter. Phase 2.75 adds scalar GPR/SIMD FMOV bit transfers (Sd/Wn, Wd/Sn, Dd/Xn, Xd/Dn); Phase 2.76 adds scalar S/D FABS/FNEG sign-bit operations; Phase 2.77 adds scalar S/D FADD with integer significands, nearest-even rounding and limited sticky FPSR flags when FPCR is zero. Phase 2.78 adds scalar S/D FSUB by sign-inverting the second finite operand and reusing that bounded integer arithmetic path. Phase 2.79 adds scalar S/D FMUL using exact `u128` significand products and explicit nearest-even packing, including tiny subnormal results and bounded IXC/UFC/OFC flags. Phase 2.80 adds scalar S/D FDIV using normalized integer ratios and exact long division, with bounded DZC/IXC/UFC/OFC status. Phase 2.81 adds scalar S/D FMADD using exact signed wide accumulation and a single final rounding, so intermediate product overflow is not exposed. FADD/FSUB/FMUL/FDIV/FMADD reject NaN/Infinity and non-default FPCR modes without changing state; FDIV also fails closed for 0/0. For the Switch Cortex-A57 baseline, scalar results clear unused upper bits; FEAT_AFP.NEP merging is not assumed. FP access traps and exception-level controls are not yet modeled. These phases do not provide general FP arithmetic, conversions, complete FPCR/FPSR exception semantics, FP16 or general AdvSIMD execution. Integer register-offset loads/stores are covered separately by Phase 2.69. Remaining CPU work includes other FP/AdvSIMD operations, vector memory, system registers and exception levels, complete exclusive/acquire-release behavior, MMU translation, deterministic scheduling, and broader ISA coverage. Host and Android ARM64 static-library validation does not demonstrate commercial-title compatibility or device performance.


## Current NCA section-integrity verification status

PR #237 (Phase 2.60) factors the hierarchical-SHA256 verifier into one generic Rust reader core and routes the normal Rust API directly through the safe `ReadAt::read_exact_at` trait. It removes the unsafe raw-pointer callback/context bridge from `verify_nca_section_integrity_from_source`. The existing exported `peanuts_nca_section_integrity_verify` C ABI remains only as a compatibility boundary and forwards into the same verifier core; a regression test covers that forwarding path. No C++ code was added.

Exact-head push workflow #50499313014 passed 301 Rust tests, host static-library build, Android ARM64 cross-build, archive verification and the migration-readiness report. The independent PR workflow #50499317412 also passed the full pipeline. This is still not a full Android APK build or on-device game test. The legacy C ABI and existing C++/Kotlin application components remain migration work and must be removed/replaced before the finished app meets the 100%-Rust requirement.

## Current ES ticket, certificate and NCA signature authentication status

PR #238 introduced the bounded Switch ES ticket parser; PR #239 corrected the packed `sTicketBody_v2` field layout and big-endian signature identifier. The authoritative packed `sTicketBody_v2` structure is exactly 0x180 bytes. An RSA-2048 signature envelope is 0x140 bytes, so the serialized signature-plus-body prefix is 0x2C0 bytes; this total file prefix must not be confused with the signed message. The ES ticket signature is verified over the 0x180-byte body only, excluding the signature envelope and any appended section data.

PR #247 / Phase 2.68 incorrectly changed the signed-body length to 0x2C0 bytes and treated the extra 0x140 bytes as an opaque signed extension. That interpretation was disproved by the upstream `SignedData<T>`, `SignatureBlock`, and packed `sTicketBody_v2` implementations: the signature block is parsed separately, then the body parser copies exactly `sizeof(sTicketBody_v2)` (0x180) bytes. Phase 2.71 supersedes this incorrect change. The parser now returns only the 0x180-byte TicketBody_v2 from `signed_ticket_body()`, retains any appended bytes through `trailing_data()`, and explicitly treats those appended bytes as untrusted, not covered by the ticket signature. Section data must not be used as authenticated rights or license policy until its own format-specific validation is implemented.

PR #240 added Rust PKCS#1 v1.5 verification for RSA-2048/RSA-4096 with SHA-1/SHA-256 and exponent 65537. Its modular multiplication uses fixed 4096-bit stack limbs without heap allocations in the inner loop. Verification consumes a caller-supplied modulus and does not itself establish a trust anchor.

PR #241 adds bounded parsing of concatenated RSA ES certificate records and validates the ticket signer path to the caller-supplied `pki_root_sign_key_modulus`. It checks fixed-width issuer/subject names, RSA modulus/exponent, unique subjects, issuer resolution, cycle/depth bounds, every certificate signature and the ticket signature over exactly the 0x180-byte TicketBody_v2. A successful call consumes the untrusted parsed ticket and returns opaque `AuthenticatedTicket` metadata. No Nintendo root or private key is embedded.

PR #242 adds common-mode title-key recovery from an `AuthenticatedTicket`. It accepts direct `ticket_commonkey_##`/`titlekek_##` entries or derives the revision key from `ticket_commonkey_source` plus `master_key_##`, then AES-128-ECB-decrypts the 16-byte ticket title-key block. The result is a zeroizing `SecretKey16`.

PR #243 adds `with_authenticated_nca_filesystem_with_ticket`. It parses the caller-supplied root modulus, certificate chain and ticket; authenticates the full RSA certificate path; requires an NCA Rights ID and AES-CTR section; verifies production NCA Sign1; and compares all 16 ticket Rights-ID bytes with the decrypted NCA header Rights ID before title-key decryption/use. The existing explicit `title.keys` path and Rights-ID-free key-area path remain available.

PR #245 adds NCA Header Sign2 verification to the authenticated Program NCA -> NPDM -> NSO loader. The 256-byte `nca_rsa_signature2_modulus` is copied from ACID bytes `[0x100, 0x200)` only after ACID RSA-PSS/SHA-256 verification succeeds; those bytes are part of the signed ACID message. The Program loader first verifies NCA Sign1 and the filesystem integrity tree, authenticates the Program's NPDM/ACID, then verifies Sign2 over NCA header body `[0x200, 0x400)` and checks the NCA Program ID matches authenticated NPDM before MOD0/NSO mapping. Existing simpler Program NSO APIs that do not authenticate NPDM do not claim Sign2 verification.

PR #247 passed its historical 326-test push/PR checks, but its signed-body length is superseded by Phase 2.71. PR #248 exact-head push and PR workflows passed 328 Rust tests, host static-library build, Android ARM64 cross-build, archive verification and readiness reporting. PR #249 Phase 2.70 exact-head push and PR workflows passed 333 Rust tests with the same host and Android ARM64 build validation.

Phase 2.70 adds caller-supplied personalized RSA2048 key parsing and OAEP-SHA256 title-key decryption. The parser accepts exactly one `eticket_rsa_keypair` record, checks the 0x210-byte layout and public exponent 65537, and wipes its temporary decoded key record. Private-key operations use RustCrypto `rsa 0.10.0` / `crypto-bigint`, with the OS-backed blinding path; RustCrypto's `PrivateKey` zeroizes its private exponent, prime factors and precomputed values on drop. Temporary plaintext is wiped after copying into a zeroizing `SecretKey16`, and OAEP failure/invalid payload-length conditions share one error. The authenticated NCA ticket resolver selects the common AES titlekek path or personalized RSA path according to the authenticated ticket key mode. This path remains validated only with synthetic generated keys and ticket fixtures.

Phase 2.71 restores the exact TicketBody_v2 signed boundary, restores the matching synthetic RSA root/leaf/certificate/ticket-signature fixture set from the pre-Phase-2.68 baseline, verifies the RSA signature over the 0x180-byte ticket body, permits bounded appended section bytes as untrusted data, and adds regressions proving body tampering fails while appended-section changes do not alter the signed message. Exact-head push CI passed 333 Rust tests, host static-library build, Android ARM64 cross-build, archive verification and migration-readiness report.

All cryptographic test fixtures use generated synthetic test-only keys and signatures. No retail Nintendo ticket, personalized console key, certificate chain or commercial NCA has been validated. Personalized key handling is not yet established against retail `prod.keys` files or console-generated tickets. ECDSA certificate/ticket verification still fails closed. Ticket section/license-policy processing, broader key-provenance enforcement and wider NCA content-format coverage are not implemented. The ticket-backed NCA filesystem path is connected and Sign2 is enforced by the authenticated-NPDM Program loader, but neither has been tested against retail content or on the target Android device. Do not claim game-launch compatibility or native performance from host/ARM64 library CI.

## Current RELRO protection status

PR #235 (Phase 2.59) has integrated RELRO end-to-end. The MOD0 parser validates LNY0/LNY1 and optional LNY2; the NSO relocation transaction commits supported RELA/RELR writes before atomically applying read-only, locked permissions to the page-aligned LNY1 range. The same transaction rolls back mappings on malformed metadata, failed relocation or failed RELRO protection. The PR-head CI passed 300 Rust tests, host static-library build, Android ARM64 cross-build, archive verification and readiness report.

The RELRO boundary is now implemented; it is not evidence that symbol-based relocations or a full Horizon process loader are complete.

## Validation pipeline
`.github/workflows/android-build.yml` runs the Rust-core validation pipeline:
- Host `cargo test` for Rust core unit and integration tests.
- Host Rust static-library build.
- Android ARM64 `cargo ndk` static-library cross-build.
- Verification that the ARM64 Rust artifact exists and is a valid archive.

This is not a full Android APK build or on-device emulator test. Do not run full device tests until the full application is complete and the user is ready for final integrated validation.

## Remaining full Rust replacement batches
1. Complete the remaining NCA trust chain: implement ECDSA certificate/ticket verification; add personalized RSA-OAEP title-key unwrapping using only caller-provided device private keys; process ticket sections/license metadata and strengthen key-provenance checks; complete NCA content-format and decryption coverage.
2. Complete title/runtime integration: wire authenticated FAC owner rights into filesystem operations and SAC/KAC authorization into service/session dispatch; add imported-symbol resolution, PLT/GOT, TLS, process arguments, process creation and service startup. Relative RELA/RELR application is already integrated.
3. Complete the remaining AArch64 CPU behavior: FP/AdvSIMD arithmetic and conversions beyond scalar FABS/FNEG, vector memory, system registers and exception levels, architecturally complete exclusive/acquire-release operations, MMU/fault handling, deterministic scheduling and broader instruction-level regressions. Integer GPR register-offset loads/stores (Phase 2.69), scalar GPR/SIMD FMOV transfers (Phase 2.75), scalar S/D FABS/FNEG (Phase 2.76), scalar S/D FSUB (Phase 2.78), and scalar S/D FMUL (Phase 2.79), and scalar S/D FDIV (Phase 2.80), and scalar S/D FMADD (Phase 2.81) are integrated, but do not complete SIMD/FP ISA support.
4. Complete Horizon HLE: SVC dispatch, handles, synchronization, IPC/HIPC/TIPC, service sessions and process/thread lifecycle.
5. Port Tegra GPU virtual memory, Maxwell command decoding, NVN state and graphics IR into Rust.
6. Implement and integrate the Vulkan renderer/orchestration in Rust, tuned for Adreno 810 without changing a title's native resolution or frame cadence.
7. Replace audio, controller/input, storage, lifecycle, telemetry and UI with Rust-owned code. Prefer a Rust Android native-activity stack; no Kotlin/Java UI in the finished architecture.
8. Delete legacy C++ sources, JNI C++ entrypoints and CMake integration only after their Rust replacements are connected and the Rust-only app is buildable and tested.

## Safety and claims
- Use lawful homebrew fixtures and user-provided content/keys only.
- Do not distribute proprietary firmware, keys or commercial ROMs.
- Cargo tests and Rust static-library builds do not demonstrate commercial game compatibility.
- Do not claim native-resolution/native-FPS gameplay, thermal behavior, memory headroom or full compatibility without actual device evidence.
- For a new chat, first inspect this handoff, active PR/head commit and newest workflow run before editing.


## Verified checkpoint update — 2026-12-19 16:22 UTC

- Latest integrated code PR: #247, Phase 2.68; merge commit `174cec5010034a17c8a6cfa686962f742fd19635`.
- Exact-head push workflow #50510324686 completed successfully. Both jobs passed: 326 Rust host tests, host static-library build, Android ARM64 cross-build, archive verification, and migration-readiness report. A later duplicate run #50510573530 was cancelled; it is not a code failure.
- Phase 2.68 PR #247's 0x2C0-byte signed-body interpretation is incorrect and superseded by Phase 2.71. The 0x2C0 value is the RSA-2048 signature envelope (0x140) plus the fixed TicketBody_v2 (0x180), not the length of the signed body.
- Phase 2.69 PR #248 is merged at `11198979818abe34ee8f350c7ef4e5a3bad2f493`. It adds AArch64 integer register-offset load/store forms with UXTW, UXTX, SXTW and SXTX index extensions, optional element-size scaling, signed/unsigned loads and fail-closed reserved-option handling. Deterministic tests cover scaled UXTX, SXTW and invalid option rejection. Push and pull-request workflows passed 328 Rust tests, host static-library build, Android ARM64 cross-build, archive verification and readiness reporting.
- Current PR #244 and #173 are stale documentation branches; do not merge them over this newer handoff. Reconcile or close only after reviewing their exact contents.
- Phase 2.70 PR #249 is merged at `ed646d7c1f66e7fa1fe7fbd7e00b77d7a9d651de`. It adds the authenticated personalized RSA-OAEP ticket-key path using the user-provided `eticket_rsa_keypair`, RustCrypto RSA 0.10, private-key zeroization and one decryption error for OAEP/payload failures. The resolver remains gated on an authenticated ticket and exact NCA Rights-ID match. Phase 2.71 corrects the ES signature-body byte range. After this phase, complete ECDSA certificate/ticket verification and ticket-section policy with authoritative format specifications, and continue CPU SIMD/FP coverage only after defining architectural state and exception semantics.
- This workflow validates the Rust static library, not a full Android APK or real-device Switch title execution. No retail ticket/NCA or Nothing Phone 3a performance claim is established.


## Verified checkpoint update — 2026-12-19 17:30 UTC

- Latest integrated PR #249 (Phase 2.70 personalized ticket RSA-OAEP) is at merge commit `ed646d7c1f66e7fa1fe7fbd7e00b77d7a9d651de`; the staging branch handoff records this as the latest integrated code milestone.
- Phase 2.71 is now submitted as PR #251, targeting `android/accelerated-integration-staging`, from `rust/phase-2.71-correct-ticket-signature-body-boundary-current-staging`. PR head: `185cdffac1f1b3ba355724631129655bd176745c`.
- Phase 2.71 restores the exact 0x180-byte TicketBody_v2 signature message, excludes the signature envelope, and preserves appended ticket section bytes only as untrusted trailing data. Synthetic certificate-chain fixture keys/signatures were restored as a matching set. Exact-head push workflow #50515860098 passed both jobs, including 333 Rust tests, host static-library build, Android ARM64 cross-build, archive verification and readiness report.
- PR #251 is open and not yet mergeable according to the initial PR snapshot. Do not merge until its branch/base status is refreshed and all required PR checks pass. After merge, verify a push workflow for the new staging commit.
- Next security milestone: ECDSA ES certificate/ticket verification and independently specified ticket-section/license-policy validation. Do not treat appended section bytes as authenticated. Continue process creation and CPU work only in non-overlapping phases.


## Verified checkpoint correction — 2026-12-19 18:32 UTC

- The current `android/accelerated-integration-staging` HEAD is `2e7e0271498bdf94f7eaf529526e4726cca86ee9` (PR #251 squash merge, Phase 2.71). This supersedes the stale feature-branch and pending-PR statements above.
- PR #251 is merged. The exact staging push workflow #50523886555 completed successfully on 2026-12-19 18:31:56 UTC. This post-merge staging validation supersedes the prior pending-gate note.
- Phase 2.71 verifies the ES ticket signature over exactly the 0x180-byte TicketBody_v2. The 0x140-byte signature envelope is separate; trailing ticket sections are retained only as untrusted data pending their own format-specific validation.
- The repository still has legacy C++ and Kotlin/Java components; the stated final target is 100% Rust, but that migration is not complete. Existing partial AArch64 interpreter coverage must not be described as a complete CPU.
- Next phase should be a small, separately tested Rust CPU or process-runtime increment. Before selecting it, inspect the current decoder, state model, and regression coverage; do not duplicate the already merged register-offset integer load/store work (PR #248) or the ticket-boundary correction (PR #251).
- Device compatibility, commercial-title execution, native-resolution performance and native frame cadence remain unverified on the Nothing Phone 3a A059.

## Phase 2.72 — AArch64 SIMD register-file foundation (PR validation pending)

- Added `a64_fp.rs` with a bounded V0–V31 128-bit register bank, checked 8/16/32/64/128-bit lane access, scalar 64-bit write semantics (upper half cleared), and deterministic unit tests for lane preservation and invalid indices/widths.
- Exported the module from `lib.rs`. This is architectural state groundwork only: no SIMD/FP instruction decoding, arithmetic, FPCR/FPSR exception semantics, or integration into `A64State` is claimed yet.
- Feature branch: `rust/phase-2.72-aarch64-vector-register-state`, based on staging HEAD `ba7a8fdbe9be3cee269ef9931256b1ee024cf1e9`.
- New module tests: 4. Host and Android ARM64 CI must validate the branch before merge.
- Next: integrate the vector bank into CPU save/restore state, then add a narrowly scoped scalar FP/SIMD instruction family with architectural test vectors. Keep unsupported encodings fail-closed.


## Phase 2.72 review follow-up — checked lane-end arithmetic
- Audited vector register lane bounds for adversarial usize lane indices.
- Replaced unchecked shift-plus-width arithmetic with checked_add before accepting a lane range, preventing debug overflow panics and keeping malformed indices fail-closed.
- Added a regression for a lane index whose multiplication is representable but whose lane end would overflow usize.
- PR #253 remains the sole active current Rust phase; defer dependent A64State integration until exact-head Rust and Android ARM64 validation passes.


## Phase 2.73 — integrated AArch64 vector registers into CPU state

- PR #254 merged into `android/accelerated-integration-staging` at `3a711b31739d105cebd34f322aa0fd3df662d9f1` on 2026-12-20.
- Post-merge push workflow #50575926395 completed successfully. Both jobs passed: 340 Rust host unit/integration tests, host static-library build, Android ARM64 cross-build, archive verification, and migration-readiness report.
- `A64State` now owns V0–V31, so the bank participates in clone/equality and state restoration. This is architectural storage only: SIMD/FP instruction execution and FPCR/FPSR exception behavior remain unimplemented.
- The post-merge run emitted five Rust warnings. Phase 2.74 addresses the two redundant-parentheses warnings and three unused-code warnings without changing production loader behavior.

## Phase 2.74 — exhaustive vector-state snapshot/restore and warning cleanup

- Feature branch: `rust/phase-2.74-a64-vector-state-snapshot`, created from staging commit `3a711b31739d105cebd34f322aa0fd3df662d9f1`.
- Replaced the single-register vector check with exhaustive V0–V31 clone/equality/readback coverage using unique deterministic 128-bit values.
- Added full `A64State` restoration coverage for X0–X30, SP, PC, PSTATE, FPCR, FPSR, V0–V31, TPIDR_EL0 and TPIDRRO_EL0; verifies restoration clears the CPU's exclusive reservation.
- Moved the two integrity-only synthetic loader helpers and their imports behind `cfg(test)`, removed an unused private guest-memory page-count helper, and removed redundant parentheses in the RSA arithmetic. No arithmetic or production loading behavior was intentionally changed.
- Exact-head push workflow #50580655784 and PR workflow #50580678138 both completed successfully on 2026-12-20. Each passed all 341 Rust host tests, host static-library build, Android ARM64 static-library cross-build and archive verification; both migration-readiness report jobs passed.
- Cargo build/test logs show no Rust compiler warnings after this cleanup. The remaining GitHub runner notice concerns actions/checkout@v4 using Node.js 20 and is not a Rust source warning.
- This validates the Rust static library only, not the legacy Android APK or physical-device execution; no game-compatibility or performance claim is made.


## Phase 2.75 — scalar AArch64 FMOV transfers (merged)

- PR #257 merged into `android/accelerated-integration-staging` at `88d14b14d93ed5c652b9e02af1ea78bfd7ad9ee0` on 2026-12-20.
- Exact-head push workflow #50581610675 and PR workflow #50581614488 both passed all 345 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50581818352 also passed.
- Added the four scalar GPR/SIMD bit-transfer forms: `FMOV Sd, Wn`, `FMOV Wd, Sn`, `FMOV Dd, Xn`, and `FMOV Xd, Dn`. GPR register 31 uses zero-register semantics, and scalar writes zero unused upper vector bits on the Switch Cortex-A57 baseline.
- Deterministic regressions cover all directions, dirty upper-bit clearing, W/X zero-register cases, preservation of CLREX/STXR behavior, and fail-closed rejection of an FP16 transfer. No host floating-point arithmetic is used.
- This does not implement FP arithmetic, conversions, FPCR/FPSR exception behavior, FP16 or general AdvSIMD. FP access/trap controls remain unmodeled. Cargo logs had no Rust compiler warnings. No APK or physical-device/game compatibility claim is made.


## Phase 2.76 — scalar AArch64 FABS/FNEG (merged)

- PR #258 merged into staging at `b7cff076690040b0bc555c3f98041741c595326f` on 2026-12-20.
- Final push workflow #50582519542 and PR workflow #50582522736 passed all 348 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50582693323 also passed all 348 tests and both build/report jobs.
- Adds scalar S/D FABS and FNEG as raw sign-bit operations, preserving NaN payloads without host floating-point arithmetic. Cortex-A57 scalar writes clear unused upper V-register bits; FEAT_AFP.NEP merging is not assumed.
- Tests cover both sign directions, NaN payloads, signed zero, upper-bit clearing, unchanged FPCR/FPSR and fail-closed FP16 handling. Earlier decoder-polarity and signed-zero-fixture test failures were fixed before the final green runs.
- FP arithmetic, conversions, full FPCR/FPSR exception behavior, FP16 and general AdvSIMD remain unimplemented. Cargo build/test logs on the final head had no Rust compiler warnings. No APK or device/game compatibility claim is made.


## Phase 2.77 — scalar AArch64 FADD (merged)

- Feature branch: `rust/phase-2.77-scalar-fadd`, based on verified staging commit `b7cff076690040b0bc555c3f98041741c595326f`.
- Adds scalar single- and double-precision `FADD Sd, Sn, Sm` and `FADD Dd, Dn, Dm` only. Half-precision and reserved `ftype` values remain fail-closed.
- The first arithmetic slice uses integer significands and explicit round-to-nearest, ties-to-even. Exact finite sums, subnormals, signed-zero cases, inexact rounding and overflow are handled; FPSR.IXC and FPSR.OFC are accumulated as sticky flags.
- This phase requires `FPCR == 0`. Non-default rounding, FZ/DN, exception enables, NaN and infinity operands currently fail closed without changing the destination, PC or FPSR. FP access traps and exception-level state are not modeled.
- Tests cover S/D exact results, halfway ties-to-even for both even/odd retained parities, opposite-sign subtraction, large exponent gaps, sticky flags, overflow, exact subnormals, signed-zero behavior and transactional rejection of unsupported modes/operands.
- Validated implementation head `44ddf2fd02389fe4a912c1d5987e777a4089ae81`: push workflow #50583402386 and PR workflow #50583427119 both passed all 358 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Both build/test logs had zero Rust compiler warnings.
- This validates the static library only. Full APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance are not established.
- PR #259 merged into `android/accelerated-integration-staging` at `dda11939376eb278de8db9dded9c1dd6f38ae196` on 2026-12-20.
- Exact-head push workflow #50583402386 and PR workflow #50583427119 both passed all 358 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50583769783 passed all 358 tests and all build/report checks.
- This is static-library validation only; the full APK, on-device execution and game compatibility remain unverified.

## Phase 2.78 — bounded scalar AArch64 FSUB S/D (merged)

- Feature branch: `rust/phase-2.78-scalar-fsub`, based on verified staging HEAD `dda11939376eb278de8db9dded9c1dd6f38ae196`.
- Adds scalar `FSUB Sd, Sn, Sm` and `FSUB Dd, Dn, Dm`. The instruction decoder distinguishes the FSUB arithmetic opcode from FADD; FP16 and reserved `ftype` values remain unsupported.
- The Rust subtraction helper flips only the second operand's sign bit at the selected 32/64-bit width and reuses the bounded integer-significand addition engine. With `FPCR == 0`, this retains round-to-nearest, ties-to-even, signed-zero handling and the existing limited cumulative FPSR IXC/OFC model.
- NaN/Infinity operands and non-default FPCR modes fail closed without changing destination, PC or FPSR. No host floating-point arithmetic is introduced.
- Regression coverage includes S/D instruction execution, positive and negative differences, ties-to-even, signed zero, exact cancellation, overflow flags and transactional rejection.
- PR #260 merged into `android/accelerated-integration-staging` at `a2a723823105b7752177dda39af3f9ec35e629b8` on 2026-12-20.
- Exact-head push workflow #50584368103 and PR workflow #50584389367, plus post-merge staging workflow #50584547771, all passed 364 Rust tests, host static-library build, Android ARM64 static-library cross-build and archive verification. The Rust build/test logs show no compiler warnings.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.
- This phase does not implement FP16, NaN/Infinity behavior, non-default rounding/FZ/DN, complete exception/trap handling or general AdvSIMD.

## Phase 2.79 — bounded scalar AArch64 FMUL S/D (merged)

- Feature branch: `rust/phase-2.79-scalar-fmul`, based on staging HEAD `199f50a0bc4bbc2fe80de952e7f096c48143179a`.
- Adds scalar `FMUL Sd, Sn, Sm` and `FMUL Dd, Dn, Dm` only. The decoder uses the scalar two-source floating-point encoding; FP16 and reserved `ftype` variants remain fail-closed.
- The Rust helper unpacks finite operands to integer significands and binary exponents, computes the exact product in `u128` (at most 106 significant bits), and explicitly rounds to nearest, ties-to-even. It does not use host floating-point arithmetic.
- Supports signed zero, exact subnormal products, rounded tiny products, IXC/UFC, inexact rounding and OFC/IXC overflow for `FPCR == 0`. Tininess is detected before rounding; exact subnormals do not set UFC.
- NaN/Infinity operands and all non-default FPCR values fail closed. FP access traps and exception-level state remain unmodeled. This phase does not add FP16, FNMUL, fused multiply-add, divide, or general AdvSIMD.
- Regression coverage includes S/D execution, positive/negative products, two tie-to-even parities, exact subnormals, half-way underflow, signed zero, overflow, sticky FPSR behavior and transactional rejection.
- PR #261 merged into `android/accelerated-integration-staging` at `ae672bee3b6832a82643179706befacd866c280d` on 2026-12-20.
- Exact-head push workflow #50585233261 and PR workflow #50585252811, plus post-merge staging workflow #50585434883, all passed 371 Rust tests, host static-library build, Android ARM64 static-library cross-build and archive verification. The migration-readiness report job also passed on the post-merge run. Rust compiler logs contained no warnings.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.

## Phase 2.80 — bounded scalar AArch64 FDIV S/D (merged)

- Feature branch: `rust/phase-2.80-scalar-fdiv`, based on staging HEAD `f03830d058af93d721db5ee4b092113a059aa365`.
- Adds scalar `FDIV Sd, Sn, Sm` and `FDIV Dd, Dn, Dm`; the decoder matches the FDIV two-source scalar opcode while FP16/reserved `ftype` encodings remain fail-closed.
- The Rust implementation normalizes finite integer significand ratios into [1, 2), generates quotient bits by exact long division, and rounds once to nearest, ties-to-even. It uses no host floating-point arithmetic in the runtime path.
- Nonzero finite numerator divided by signed zero returns signed infinity and accumulates FPSR.DZC. Signed zero divided by a finite nonzero value preserves XOR sign. The 0/0 invalid-operation case, NaN/Infinity inputs and non-default FPCR settings fail closed without changing destination, PC or FPSR.
- For `FPCR == 0`, exact subnormal results do not set UFC; tiny inexact results set UFC and IXC; normal inexact results set IXC; overflow sets OFC and IXC. Existing sticky FPSR bits are preserved by the CPU dispatcher.
- Regression coverage includes S/D exact and inexact quotients, 1/3 rounding, exact and inexact subnormal results, half-way underflow, signed zero, positive/negative divide-by-zero, overflow, unsupported input transactional behavior, and deterministic randomized IEEE binary32/binary64 result comparisons.
- Encoding/operation reference: Arm A-profile A64 FDIV scalar definition (`https://support.arm.com/documentation/ddi0602/2021-09/SIMD-FP-Instructions/FDIV--scalar---Floating-point-Divide--scalar--`); shared pseudocode defines zero/zero as invalid, finite-nonzero/zero as signed infinity plus divide-by-zero, and the cumulative FPSR exception bit assignments.
- PR #262 merged into `android/accelerated-integration-staging` at `88245296b64aa30e301ab2b0e3588fa1d504e0f4` on 2026-12-20.
- Exact-head push workflow #50586145044 and PR workflow #50586169207, plus post-merge staging workflow #50586334906, all passed 381 Rust tests, host static-library build, Android ARM64 static-library cross-build and archive verification. The post-merge migration-readiness report also passed. The Rust test/build logs contained no compiler warnings.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.

## Phase 2.81 — bounded scalar AArch64 FMADD S/D (merged)

- Feature branch: `rust/phase-2.81-scalar-fma`, based on staging HEAD `82d9bd53403136ee23eb236b2d76307db806e3bc`.
- Adds scalar `FMADD Sd, Sn, Sm, Sa` and `FMADD Dd, Dn, Dm, Da`. The decoder matches only the FMADD scalar encoding with `ftype` S/D; FP16 and reserved variants remain fail-closed.
- Runtime arithmetic is fused: finite operands are unpacked to integer significands/exponents, the exact product and addend are aligned in a 66-limb unsigned accumulator, signs are combined exactly, and the final result is rounded once to nearest, ties-to-even. No intermediate rounded product is formed and no host FMA is called.
- Supports signed zero, exact cancellation, exact/inexact subnormal results, bounded IXC/UFC flags and OFC/IXC overflow. Exact finite cancellation can avoid an intermediate product overflow as required by fused semantics.
- NaN/Infinity operands and non-default FPCR settings fail closed without changing destination, PC or FPSR. FP16, FMSUB/FNMADD/FNMSUB, fused exceptions/traps and broader AdvSIMD remain outside this phase.
- Regression coverage includes exact S/D execution, a single-rounding distinguisher, exact cancellation, signed zero, tiny underflow, overflow, non-finite and FPCR rejection, and deterministic randomized binary32/binary64 comparisons with test-only IEEE `mul_add` references.
- Architectural source: Arm A64 FMADD definition and encoding (`https://support.arm.com/documentation/111181/2025-09_ASL1/SIMD-FP-Instructions/FMADD--Floating-point-fused-multiply-add--scalar--`); operation is `(Vn * Vm) + Va` without intermediate rounding.
- PR #263 merged into `android/accelerated-integration-staging` at `3e7e78de0edb1d425cb9c56b7ea1c430ca37a39c` on 2026-12-20.
- Exact-head push workflow #50587317736 and PR workflow #50587363725, plus post-merge staging workflow #50587569851, all passed 391 Rust tests, host static-library build, Android ARM64 static-library cross-build and archive verification. The push, PR and post-merge migration-readiness report jobs passed. Rust test/build logs contained no compiler warnings.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.


## Phase 2.82 — bounded scalar AArch64 FMSUB S/D (merged)

- Feature branch: `rust/phase-2.82-scalar-fmsub`, based on verified staging HEAD `e76c41f2205cbc87cc64c4d1657dc04e8b57de84`.
- Adds scalar `FMSUB Sd, Sn, Sm, Sa` and `FMSUB Dd, Dn, Dm, Da`. A64 semantics are `Sa - (Sn * Sm)`: the product is negated and then the third source operand is added; the addend itself is not negated.
- The CPU decoder recognizes the FMSUB scalar opcode separately from FMADD and dispatches both through the shared fixed-width 66-limb exact-integer fused accumulator. FMSUB flips the product sign before exact sign combination, so no intermediate product rounding/overflow is observed and the final result is rounded once to nearest, ties-to-even.
- For finite S/D operands with `FPCR == 0`, preserves signed-zero rules and supports exact/inexact subnormals, bounded FPSR IXC/UFC, OFC/IXC overflow, and exact fused cancellation where a separately rounded product would overflow. The runtime path uses integer arithmetic only; host `mul_add` appears only in test references.
- NaN/Infinity operands and non-default FPCR settings fail closed without mutating destination, PC or FPSR. FP16 and reserved encodings, FNMADD/FNMSUB, full exception/trap behavior and general AdvSIMD remain outside this phase.
- Regression coverage adds S/D arithmetic and CPU execution, architectural operand-order fixtures, a fused-versus-separate single-rounding distinguisher, signed zero, exact and inexact subnormal results, fused overflow cancellation, overflow flags, unsupported-input transactional rejection, and 4,096-sample deterministic finite binary32 and binary64 reference comparisons.
- Architectural source: Arm A-profile A64 FMSUB definition and pseudocode (`https://support.arm.com/documentation/ddi0602/2021-09/SIMD-FP-Instructions/FMSUB--Floating-point-Fused-Multiply-Subtract--scalar--`), which defines the negated-product-plus-addend operation and S/D variants.
- PR #264 merged into `android/accelerated-integration-staging` at `c43cbf9d3e95713c7b6c2892a9de499fbf9a7073` on 2026-12-20.
- Exact-head push workflow #50590296349 and PR workflow #50590325936, plus post-merge staging workflow #50590513114, all passed 400 Rust tests, host static-library build, Android ARM64 static-library cross-build and archive verification. The migration-readiness report jobs on push and post-merge runs also passed. Rust test/build logs contained no compiler warnings.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.



## Phase 2.83 — bounded scalar AArch64 FNMADD S/D (merged)

- Feature branch: `rust/phase-2.83-scalar-fnmadd`, based on staging HEAD `1cb423c48a8c83b1493ad2d17ea35fa1be03d13c`.
- Adds scalar `FNMADD Sd, Sn, Sm, Sa` and `FNMADD Dd, Dn, Dm, Da`. A64 semantics are `-(Sn * Sm) - Sa`: both the product and the addend are negated before the fused combination.
- Generalizes the existing exact fused integer helper to independently control product and addend signs. It retains the 66-limb exact accumulator and single final round-to-nearest/ties-to-even; no host floating-point arithmetic is used at runtime.
- Decoder recognizes the FNMADD opcode independently of FMADD/FMSUB. FP16 and reserved encodings remain fail-closed.
- Regression coverage includes S/D CPU execution, fused-versus-separate single-rounding differentiation, signed-zero rules, exact/inexact subnormals, fused overflow cancellation, overflow flags, fail-closed nonfinite/unsupported-FPCR behavior, and deterministic randomized finite binary32/binary64 comparisons.
- Architectural source: Arm A-profile A64 FNMADD definition and operation pseudocode (`https://support.arm.com/documentation/ddi0602/2021-09/SIMD-FP-Instructions/FNMADD--Floating-point-Negated-fused-Multiply-Add--scalar--`), which describes negated product and negated third operand.
- PR #267 merged into `android/accelerated-integration-staging` at `760abccffafe551b84cffddb73549d638f447937` on 2026-12-20.
- Exact-head push workflow #50593391071 and PR workflow #50593392955 both passed 409 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50593604346 passed the same 409 tests and build/report checks.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.

## Phase 2.84 — bounded scalar AArch64 FNMSUB S/D (merged)

- Feature branch: `rust/phase-2.84-scalar-fnmsub`, based on staging HEAD `760abccffafe551b84cffddb73549d638f447937`.
- Adds scalar `FNMSUB Sd, Sn, Sm, Sa` and `FNMSUB Dd, Dn, Dm, Da`. A64 semantics are `(Sn * Sm) - Sa`: only the addend sign is inverted before dispatching through the exact FMADD arithmetic engine.
- Adds a distinct decoder arm for the FNMSUB 3-source opcode. The helper flips the S/D sign bit of the addend and reuses the exact integer fused path, preserving one final rounding and the existing bounded FPSR behavior.
- Regression coverage includes S/D helper and interpreter execution, operand-order tests, sticky FPSR preservation, and fail-closed unsupported FP modes/element widths. FP16 and reserved encodings remain unsupported.
- During validation, the first run exposed two incorrect expected values in the new D-precision regression (409 passed, 2 failed); the fixtures expected +5.5 although the architectural result is -5.5. The assertions were corrected without changing production arithmetic or decoding.
- Architectural source: Arm A-profile A64 FNMSUB definition and pseudocode (`https://support.arm.com/documentation/ddi0602/2021-09/SIMD-FP-Instructions/FNMSUB--Floating-point-Negated-fused-Multiply-Subtract--scalar--`), which defines the third operand as the minuend and the operation as product minus addend.
- PR #268 merged into `android/accelerated-integration-staging` at `6d0ccd8204a83e530844d8d64dc20885a9b3e1c7` on 2026-12-20.
- Exact-head push workflow #50607923155 and PR workflow #50607926787 both passed 411 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50609025038 passed all 411 tests and the same build/report checks.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.


## Phase 2.85 — bounded scalar AArch64 FSQRT S/D (merged)

- Feature branch: `rust/phase-2.85-scalar-fsqrt`, based on staging HEAD `1395c824a3e97e945cd1f0b8cf02c92a6c8237a6`.
- Adds scalar `FSQRT Sd, Sn` and `FSQRT Dd, Dn`. The decoder matches the scalar FSQRT opcode for S/D and rejects FP16/reserved `ftype` encodings.
- The runtime helper unpacks the finite nonnegative operand to an integer significand and binary exponent, scales the radicand to the target precision, computes its floor square root with Newton iteration in `u128`, and uses the exact square-root remainder for nearest rounding. No host floating-point arithmetic is used at runtime.
- Signed zero is preserved. Exact square roots leave FPSR unchanged; inexact finite positive roots accumulate FPSR.IXC. The square root of any positive binary32/binary64 subnormal is normal, so this bounded result path does not produce UFC. Negative nonzero values, NaN/Infinity and non-default FPCR modes fail closed because complete invalid-operation/trap semantics remain outside scope.
- Regression coverage includes S/D CPU execution, exact and inexact roots, positive/negative zero, smallest and largest subnormal inputs, exact-subnormal cases that must not set IXC, unsupported-input transactional rejection, and deterministic randomized positive finite binary32/binary64 comparisons with test-only host `sqrt` references.
- Architectural source: Arm A-profile A64 FSQRT scalar definition and pseudocode (`https://support.arm.com/documentation/ddi0602/2022-12/SIMD-FP-Instructions/FSQRT--scalar---Floating-point-Square-Root--scalar--`), including the S/D encoding variants and scalar `FPSqrt` operation.
- PR #269 merged into `android/accelerated-integration-staging` at `163e6521f899b33d835a63b92734fd825ad04b4a` on 2026-12-20.
- Exact-head push workflow #50609984489 and PR workflow #50610234932 both passed 419 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50610408488 passed all 419 tests and the same build/report checks.
- Initial FSQRT test fixtures incorrectly expected IXC for exact roots of selected subnormals. The expectations were corrected for binary32 `2 × min-subnormal` and binary64 `min-subnormal`; no production arithmetic change was required. Final exact-head push, PR and post-merge workflows are all green.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.


## Phase 2.86 — bounded scalar AArch64 FCMP S/D register form (merged)

- Feature branch: `rust/phase-2.86-scalar-fcmp`, based on staging HEAD `86dc0123c3d481d3f647b4049c3f341f58f51d5e`.
- Adds scalar register-register `FCMP Sn, Sm` and `FCMP Dn, Dm` decoding. The decoder uses the A64 scalar compare register form and explicitly excludes the separate compare-with-zero encoding. FP16/reserved element types fail closed.
- The comparison helper uses only the encoded IEEE sign and magnitude fields; it treats `+0` and `-0` as equal and reverses magnitude ordering for two negative finite values. It returns the architectural PSTATE.NZCV nibble: less `1000`, equal `0110`, greater `0010`.
- The CPU dispatcher updates only PSTATE.NZCV, preserving the lower 28 PSTATE bits and leaving FPSR unchanged. Branch integration coverage verifies that `B.LT` consumes the comparison's N flag.
- Only finite S/D operands with `FPCR == 0` are currently supported. NaN/Infinity and non-default FPCR fail closed without changing PSTATE, PC or FPSR. Compare-with-zero, FCMPE, FP16, unordered-result handling and full FP exception behavior remain outside this slice.
- Regression coverage includes positive/negative ordering, signed-zero equality, subnormal/normal boundaries, transactional rejection, CPU execution, PSTATE/FPSR preservation, conditional branch integration, decoder exclusion of compare-with-zero/FP16, and deterministic randomized finite binary32/binary64 comparisons against test-only `partial_cmp` references.
- Architectural source: Arm A-profile A64 FCMP scalar definition and decode pseudocode (`https://support.arm.com/documentation/ddi0602/2025-06/SIMD-FP-Instructions/FCMP--Floating-point-quiet-compare--scalar--`); the register form compares Vn/Vm and writes PSTATE.NZCV. Unordered comparisons architecturally set `0011`, but non-finite operands are intentionally rejected by this bounded implementation.
- PR #270 merged into `android/accelerated-integration-staging` at `5b1a49c94947b1e4f072782242029e4a35371ca2` on 2026-12-20.
- Exact-head push workflow #50611347819 and PR workflow #50611774643 both passed 428 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50612031188 passed all 428 tests and the same build/report checks.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.


## Phase 2.87 — bounded scalar AArch64 FCMP S/D compare with zero (merged)

- Feature branch: `rust/phase-2.87-scalar-fcmp-zero`, based on staging HEAD `508d96141c49875f6de715d9db23eab93fd9328f`.
- Extends the existing scalar S/D FCMP decoder to support the architectural immediate-zero form `FCMP Sn, #0.0` and `FCMP Dn, #0.0`, while retaining register-register FCMP through the same comparator and NZCV update path.
- The decoder explicitly checks the immediate-zero encoding's fixed Rm field, so a nonzero Rm does not alias the zero form. Unsupported FP16/reserved types remain fail-closed.
- The implementation compares the finite operand against encoded +0, preserving the architectural equality of +0 and -0. NZCV and FPSR behavior remain shared with Phase 2.86.
- Only finite S/D operands with `FPCR == 0` are supported. NaN/Infinity and non-default FPCR continue to fail closed without mutation; complete unordered/exception semantics and FCMPE remain future work.
- Regression coverage includes S/D immediate-zero execution, negative/positive values and signed zero, PSTATE/FPSR preservation, non-finite and unsupported-FPCR transactional rejection, nonzero-Rm rejection and FP16/reserved decoder rejection.
- Architectural source: Arm A-profile A64 FCMP scalar definition and decode pseudocode (`https://support.arm.com/documentation/ddi0602/2025-06/SIMD-FP-Instructions/FCMP--Floating-point-quiet-compare--scalar--`), including the immediate-zero form and its fixed encoding fields.
- PR #271 merged into `android/accelerated-integration-staging` at `a933fc628e1ed1a4dda3e180e2fdf524c9b25d11` on 2026-12-20.
- Exact-head push workflow #50612779753 and PR workflow #50613059262 both passed 431 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50613312159 passed all 431 tests and the same build/report checks.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.


## Phase 2.88 — bounded scalar AArch64 FCSEL S/D (merged)

- Feature branch: `rust/phase-2.88-scalar-fcsel`, based on staging HEAD `f72a2159196663905cec35a1bd2d1f175f799209`.
- Adds scalar `FCSEL Sd, Sn, Sm, cond` and `FCSEL Dd, Dn, Dm, cond` decoding and execution in the Rust A64 interpreter.
- The decoder supports S/D element types, rejects reserved FP16/ftype encodings, and selects the first source when the A64 condition holds or the second source otherwise. The `NV` encoding is handled as always true for FCSEL per the architectural `ConditionHolds` behavior.
- Selection copies the raw low 32/64 source bits with no floating-point operation, preserving NaN payloads and signed-zero bit patterns. Scalar register write semantics clear unused upper vector bits. PSTATE and FPSR remain unchanged.
- Regression coverage includes S/D execution, true/false EQ/NE/LT conditions, NV always-true behavior, raw NaN payload preservation, upper-lane clearing, unchanged PSTATE/FPSR and transactional rejection of reserved element types.
- Architectural source: Arm A-profile A64 FCSEL scalar encoding and operation (`https://support.arm.com/documentation/ddi0602/2022-06/SIMD-FP-Instructions/FCSEL--Floating-point-Conditional-Select--scalar--`); FCSEL selects Vn or Vm according to `ConditionHolds(cond)`.
- PR #274 merged into `android/accelerated-integration-staging` at `baec882e2da8ac245d63cb97293e6b5a3708c460` on 2026-12-20.
- Exact-head push workflow #50613681216 and PR workflow #50613864769 both passed 433 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. The first post-merge staging workflow #50614069758 was cancelled after a superseding push; successor staging workflow #50614134242 passed all 433 Rust tests, host static-library build, Android ARM64 cross-build and artifact verification. This validates the Rust static library only.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.


## Phase 2.89 — bounded scalar AArch64 FMOV immediate S/D (merged)

- Feature branch: `rust/phase-2.89-scalar-fmov-imm`, based on staging HEAD `59cc01c0032506915ff2c7a486e84e52eb2fc091`.
- Adds scalar `FMOV Sd, #imm` and `FMOV Dd, #imm` decoding and execution.
- The integer-only `scalar_fmov_immediate` helper expands the architectural imm8 fields into binary32/binary64 sign, exponent and fraction bit fields. Runtime execution performs no host floating-point operations.
- Scalar writes clear unused upper vector-register bits and preserve PSTATE/FPSR. Reserved ftype=10 and unsupported element widths fail closed without mutating destination or PC.
- Regression coverage includes representative positive/negative S/D immediates, 1.0/1.5/2.0 patterns, reserved-element transactional rejection, and exhaustive checks of all 256 imm8 values for both binary32 and binary64 against an independent test-only numeric reference.
- Architectural source: Arm A-profile A64 FMOV scalar immediate definition and `VFPExpandImm` pseudocode (`https://support.arm.com/documentation/ddi0602/2023-09/SIMD-FP-Instructions/FMOV--scalar--immediate---Floating-point-move-immediate--scalar--`).
- PR #275 merged into `android/accelerated-integration-staging` at `d4fe390058730398daa7f743cde615dcd6e245e5` on 2026-12-20.
- Exact-head push workflow #50614869160 and PR workflow #50615011322 both passed 437 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50615189249 passed all 437 tests and the same build/report checks.
- Initial validation caught a D-immediate fixture encoding typo and an overly broad text replacement that altered an unrelated halfway-rounding expected value; both were corrected. Final push, PR and post-merge workflows are green.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.


## Phase 2.90 — scalar AArch64 FCMP/FCMPE NaN and infinity semantics (merged)

- Feature branch: `rust/phase-2.90-scalar-fcmpe`, based on staging HEAD `21d21274e58a8712193f5d64a6cdad6ba5b90ebe`. PR #277 merged on 2026-12-20 into staging at `a4183e97a1c8bf0ae0d84b92cc4ac8e2778cb6f3`.
- Extends the Rust scalar comparison primitive to classify infinities and NaNs from IEEE-754 encodings, without host floating-point operations in runtime execution. Infinities retain numeric ordering; NaNs produce unordered NZCV `0011`.
- Adds FCMPE S/D register and compare-with-zero decode paths alongside FCMP. Quiet FCMP raises FPSR.IOC only for signaling NaNs; signaling FCMPE raises IOC for any NaN. FPSR status bits are accumulated.
- Keeps nonzero/unsupported FPCR configurations and FP16/reserved encodings fail-closed. Synchronous FP exception traps, alternate rounding/flush modes and full scalar FP exception behavior remain future work.
- Deterministic helper and CPU-execution regressions cover finite ordering, signed zero, infinities, quiet/signaling NaNs, unordered NZCV, FCMP-vs-FCMPE invalid-operation differences, cumulative FPSR.IOC, non-default FPCR rejection and reserved compare-zero encodings.
- Architectural basis: Arm A-profile A64 [FCMP](https://support.arm.com/documentation/ddi0602/2025-06/SIMD-FP-Instructions/FCMP--Floating-point-quiet-compare--scalar--) and [FCMPE](https://arm.jonpalmisc.com/latest_aarch64/fcmpe_float) definitions and decode pseudocode. Unordered comparisons set NZCV `0011`; quiet FCMP signals on signaling NaNs, while FCMPE signals on all NaNs.
- Exact-head push workflow #50615713360 and PR workflow #50615744803 both passed 441 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, ARM64 artifact verification and migration-readiness report. Post-merge staging workflow #50615973200 also passed all 441 Rust tests and the same host/Android ARM64 build and artifact checks, plus the migration-readiness report.
- This is Rust static-library CPU work only; it does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 2.91 — bounded scalar AArch64 FMAX/FMIN S/D (merged)

- Feature branch: `rust/phase-2.91-scalar-fmax-fmin`, based on staging HEAD `a4183e97a1c8bf0ae0d84b92cc4ac8e2778cb6f3`.
- Adds scalar `FMAX Sd, Sn, Sm`, `FMAX Dd, Dn, Dm`, `FMIN Sd, Sn, Sm` and `FMIN Dd, Dn, Dm` to the Rust A64 interpreter.
- The runtime helper orders finite values and signed infinities using integer sign/magnitude fields only. It handles the default FPCR.AH=0 zero rule: FMAX returns +0 when comparing opposite-signed zeros, while FMIN returns -0.
- Selected values are copied as raw scalar bits. PSTATE and FPSR remain unchanged. NaNs, non-default FPCR configurations and reserved element types fail closed transactionally because complete NaN propagation, exception flags and traps are not implemented in this slice.
- FMAX/FMIN use their own error enum so FCMP/FCMPE comparison semantics can evolve independently.
- Regression coverage includes S/D CPU execution, finite positive/negative ordering, positive/negative infinity, signed-zero selection, NaN and unsupported-FPCR transactional rejection, reserved ftype rejection and deterministic randomized finite binary32 reference comparisons.
- Architectural sources: Arm A-profile A64 [FMAX scalar](`https://www.scs.stanford.edu/~zyedidia/arm64/fmax_float.html`) and [FMIN scalar](`https://www.scs.stanford.edu/~zyedidia/arm64/fmin_float.html`) definitions and encoding diagrams.
- PR #279 merged into `android/accelerated-integration-staging` at `e7a674db1f3381a550d25fead9c20e972d1c7a77` on 2026-12-20.
- Exact-head push workflow #50616137510 and PR workflow #50616325496 both passed 447 Rust tests, host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50616545858 passed all 447 tests and the same host/Android ARM64 artifact and readiness checks.
- These workflows validate the Rust static library only. Full Android APK packaging, physical-device execution, commercial-title compatibility and native-resolution/native-FPS performance remain unverified.



## Phase 2.92 — scalar AArch64 SCVTF/UCVTF S/D (merged)

- PR #280 merged into `android/accelerated-integration-staging` at `9a20d5a58c3d0ab4bbcdfad68bdaed52c1c7cb20` on 2026-12-20. Feature branch: `rust/phase-2.92-scalar-scvtf-ucvtf-v2`; source head `afe16ef6033e407d2c3e6283c4dba6c055b73522`.
- Adds signed \`SCVTF\` and unsigned \`UCVTF\` scalar conversions from W/X registers to S/D registers. FP16, reserved element types and unsupported encodings are rejected.
- Runtime conversion is integer-only: it derives the unsigned magnitude, normalizes the significand, rounds to nearest/ties-to-even and never uses host floating-point operations. Supported mode is FPCR zero; inexact conversions OR FPSR.IXC into sticky status.
- Regression coverage includes signed/unsigned 32/64-bit inputs, S/D outputs, zero and integer extrema, nearest-even halfway cases, sticky IXC, unsupported FPCR/type handling and deterministic randomized tests against test-only IEEE references.
- Architectural references: Arm A-profile A64 [SCVTF scalar integer conversion](https://www.scs.stanford.edu/~zyedidia/arm64/scvtf_float_int.html) and [UCVTF scalar integer conversion](https://support.arm.com/documentation/ddi0602/2025-06/SIMD-FP-Instructions/UCVTF--scalar--integer---Unsigned-integer-convert-to-floating-point--scalar--).
- Exact-head push workflow #50617116210 and independent PR workflow #50617119884 both passed 453 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, archive verification and migration-readiness report. Post-merge staging workflow #50617825558 also passed all 453 tests and the same host/Android ARM64 build, artifact and readiness checks.
- This is Rust static-library CPU work only; it does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 2.93 — scalar AArch64 SCVTF/UCVTF FPCR rounding modes (merged)

- PR #281 merged into `android/accelerated-integration-staging` at `06f30995b1efde018817f7ad1c856993e1500afa` on 2026-12-20. Feature branch: `rust/phase-2.93-scvtf-ucvtf-fpcr-rounding`; source head `3e9e922477c9fbf9ed77187160ad56ff3691d791`.
- Extends the integer-only binary32/binary64 scalar signed/unsigned integer-to-FP conversion path to honor all four FPCR.RMode settings: nearest/ties-to-even, toward +infinity, toward -infinity and toward zero.
- Only FPCR.RMode[23:22] may be nonzero. Flush-to-zero, default-NaN, exception-enable and other FPCR controls remain fail-closed.
- Inexact conversions continue to accumulate FPSR.IXC. Directed rounding is sign-aware: positive and negative signed inputs round in the correct direction; unsigned inputs use the positive direction.
- Regression coverage adds helper-level tie cases for all four rounding modes, negative directed-rounding cases, CPU execution of SCVTF with +infinity and -infinity modes, and preserves rejection of unsupported FPCR controls.
- Runtime conversion remains integer-only; no host floating-point operations were added.
- Exact-head push workflow #50618749992, independent PR workflow #50618753257 and post-merge staging workflow #50619007635 all passed 455 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report.
- The first CI attempt failed because a pre-existing rejection test still expected RMode=+infinity to be unsupported. The test was corrected to reject a different unsupported FPCR control bit; implementation behavior was retained. Both corrected exact-head workflows passed.
- This is Rust static-library CPU work only and does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 2.94 — scalar AArch64 FCVTZS/FCVTZU S/D to W/X (merged)

- PR #282 merged into `android/accelerated-integration-staging` at `e6b47270dca9ef8284caad64cbf147371b0405b1` on 2026-12-20. Feature branch: `rust/phase-2.94-scalar-fcvtzs-fcvtzu`; source head `4957c9859d1168b4151504978af7479dbdb8e855`.
- Adds scalar `FCVTZS` and `FCVTZU` integer conversions for binary32/binary64 S/D operands to 32-bit/64-bit W/X destinations. The instruction's rounding mode is fixed toward zero and is independent of FPCR.RMode.
- Runtime conversion uses IEEE field extraction, integer significand shifts and sign/range checks; no host floating-point arithmetic is used.
- In-range fractional inputs accumulate FPSR.IXC. Signed zero converts exactly to integer zero. FPCR.RMode is accepted but ignored as required by the fixed instruction rounding mode; other FPCR controls fail closed.
- Non-finite and out-of-range operands fail closed transactionally in this initial bounded slice. Architectural saturation and FPSR.IOC handling for those cases, FP16, and synchronous FP traps are not claimed.
- Regression coverage includes signed/unsigned conversion, S/D source and W/X destination widths, negative and fractional values, signed minimum boundaries, sticky IXC, FPCR.RMode independence, reserved element types and transactional rejection.
- Architectural references: Arm A-profile A64 [FCVTZS scalar integer](https://www.scs.stanford.edu/~zyedidia/arm64/fcvtzs_float_int.html) and [FCVTZU scalar integer](https://www.scs.stanford.edu/~zyedidia/arm64/fcvtzu_float_int.html).
- Exact-head push workflow #50619872476, independent PR workflow #50619898819 and post-merge staging workflow #50620118460 all passed 460 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report.
- This is Rust static-library CPU work only; it does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.

## Phase 2.95 — scalar AArch64 FCVTNS/FCVTNU S/D to W/X (merged)

- PR #283 merged into `android/accelerated-integration-staging` at `d6e17606b98ad732dad00002bf9cecf47a9253e7` on 2026-12-20. Feature branch: `rust/phase-2.95-scalar-fcvtns-fcvtnu`; source head `d26742285a4f49380bd309514202c4e4fbe68383`.
- Extends the integer-only scalar FP-to-integer conversion core with nearest/ties-to-even rounding and adds scalar `FCVTNS` and `FCVTNU` decoding for binary32/binary64 sources and 32-bit/64-bit W/X destinations.
- The fixed instruction rounding mode is independent of FPCR.RMode. Inexact results accumulate FPSR.IXC; FPCR control bits other than RMode remain fail-closed.
- The shared conversion helper preserves Phase 2.94's bounded behavior: non-finite and out-of-range operands fail closed transactionally. Architectural saturation and FPSR.IOC for those cases, FP16 and synchronous FP traps remain incomplete.
- Regression coverage includes positive and negative half-way cases, even/odd tie selection, signed/unsigned destinations, S/D source formats, W/X destination sizes, FPSR stickiness and CPU instruction execution with non-default FPCR.RMode.
- Architectural references: Arm A-profile A64 [FCVTNS scalar](https://www.scs.stanford.edu/~zyedidia/arm64/fcvtns_float.html) and [FCVTNU scalar](https://www.scs.stanford.edu/~zyedidia/arm64/fcvtnu_float.html).
- Exact-head push workflow #50620532529 and independent PR workflow #50620555469 passed 462 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report. Post-merge staging workflow #50621657617 also passed all 462 tests and the same host/Android ARM64 build, artifact and readiness checks.
- This is Rust static-library CPU work only; it does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 2.96 — scalar AArch64 FCVTAS/FCVTAU S/D to W/X (merged)

- PR #284 merged into `android/accelerated-integration-staging` at `5ec3fd1dc9e34489db6ee84f76041bda023aa4e9` on 2026-12-20. Feature branch: `rust/phase-2.96-scalar-fcvtas-fcvtau`; source head `0ff7e4792637a91e357a12d6daf5514b7c277cb1`.
- Extends the shared integer-only scalar FP-to-integer conversion helper with nearest/ties-away-from-zero rounding and adds scalar `FCVTAS` and `FCVTAU` decoding for binary32/binary64 sources and 32-bit/64-bit W/X destinations.
- The fixed instruction rounding mode is independent of FPCR.RMode. Inexact results accumulate FPSR.IXC; other FPCR controls remain fail-closed.
- The shared helper preserves bounded behavior: non-finite and out-of-range operands fail closed transactionally. Architectural saturation/IOC for those cases, FP16 and synchronous FP traps remain incomplete.
- Regression coverage includes positive/negative halfway cases, signed and unsigned conversions, S/D sources, W/X destinations, FPCR.RMode independence, sticky FPSR and CPU execution. Instruction fixtures were assembled for AArch64 and their encodings inspected before adding the decoder paths.
- Exact-head push workflow #50621873146 and independent PR workflow #50621893691 both passed 464 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report. Post-merge staging validation is pending.
- This is Rust static-library CPU work only; it does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.

## Phase 2.97 — scalar AArch64 FCVTPS/FCVTPU/FCVTMS/FCVTMU S/D to W/X (merged)

- PR #285 merged into `android/accelerated-integration-staging` at `c56cd27ebd8a60c31412d7c6d852a80bf3062bd8` on 2026-12-20. Feature branch: `rust/phase-2.97-scalar-fcvtpm-directed-rounding`; source head `c802c2f6f9ae914e46afaa7895cc3aab77141516`.
- Adds scalar `FCVTPS` and `FCVTPU` conversions (round toward +infinity) and `FCVTMS` and `FCVTMU` conversions (round toward -infinity), for binary32/binary64 S/D operands and 32-bit/64-bit W/X destinations.
- Extends the shared integer-only scalar FP-to-integer engine; fixed instruction rounding is independent of FPCR.RMode. Inexact results accumulate FPSR.IXC.
- The existing bounded failure behavior is retained: non-finite and out-of-range operands fail closed transactionally, while unsupported FPCR controls, FP16 and synchronous exception traps remain incomplete.
- Regression coverage includes sign-aware directed rounding for positive and negative values, exact integers, all four opcode variants, source/destination widths, sticky FPSR, PSTATE preservation and FPCR.RMode independence. Instruction fixtures were assembled for AArch64 and their encodings inspected before adding the decoder paths.
- Exact-head push workflow #50622238542, independent PR workflow #50622264424 and post-merge staging workflow #50622572304 all passed 466 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report.
- This is Rust static-library CPU work only; it does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 2.98 — scalar AArch64 FRINTN/A/P/M/Z/I/X (merged)

- PR #286 merged into `android/accelerated-integration-staging` at `a99a5b2d3245a6d4ae46f42559a3210313650c3d` on 2026-12-20. Feature branch: `rust/phase-2.98-scalar-frint-rounding`; source head `b362900d18e9713f16c77be81362b487a05dd517`.
- Adds scalar `FRINTN`, `FRINTA`, `FRINTP`, `FRINTM`, `FRINTZ`, `FRINTI` and `FRINTX` for binary32/binary64 S/D operands.
- Runtime rounding is integer-only and reuses the checked scalar FP-to-integer and integer-to-FP paths. Fixed-mode FRINT variants ignore FPCR.RMode; FRINTI/FRINTX select the mode from FPCR.RMode. Negative zero is preserved after negative fractional inputs round to zero.
- Only FRINTX accumulates FPSR.IXC for inexact rounding; the other variants suppress IXC. Infinities pass through unchanged. NaNs and unsupported FPCR control bits fail closed transactionally until NaN propagation and full exception/trap semantics are implemented.
- Regression coverage includes every rounding mode, positive/negative halfway values, positive/negative directed rounding, FRINTI/FRINTX FPCR behavior, IXC differences, signed-zero preservation, large integral values, infinity passthrough and transactional NaN/reserved-type rejection.
- Instruction fixtures were assembled for AArch64 and their encodings inspected before adding the decoder paths.
- Exact-head push workflow #50623036305, independent PR workflow #50623059691 and post-merge staging workflow #50623296271 all passed 470 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report.
- This is Rust static-library CPU work only; it does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 2.99 — scalar AArch64 FMAXNM/FMINNM S/D (merged)

- PR #287 merged into `android/accelerated-integration-staging` at `cd9580a0086656fe352fd7b1a79b59240e962b98` on 2026-12-20. Feature branch: `rust/phase-2.99-scalar-fmaxnm-fminnm`; source head `c5a9b61ede0fea8f2afbbb6f357a382ba621fa32`.
- Adds scalar `FMAXNM` and `FMINNM` decoding for binary32/binary64 S/D values.
- When exactly one operand is NaN, the numeric operand is selected. Quiet NaNs do not set FPSR.IOC; signaling NaNs accumulate FPSR.IOC. Numeric operands continue through the existing integer-only ordering path, including signed-zero rules and infinities.
- Both-NaN inputs fail closed transactionally until NaN payload/default-NaN propagation semantics are implemented. Non-default FPCR controls remain unsupported.
- Regression coverage includes S/D instruction execution, quiet/signaling NaN with numeric operands, sticky IOC, both-NaN rejection and unchanged destination/PC/FPSR on unsupported inputs. Instruction fixtures were assembled for AArch64 and inspected before adding the decode paths.
- Exact-head push workflow #50623668266, independent PR workflow #50623690814 and post-merge staging workflow #50624048493 all passed 473 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report.
- This is Rust static-library CPU work only; it does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 3.00 — scalar AArch64 FCVT S/D precision conversion (merged)

- PR #288 merged into `android/accelerated-integration-staging` at `e241bbd492ea544fc3ceaa886428369a34ff1bd9` on 2026-12-20. Feature branch: `rust/phase-3.00-scalar-fcvt-precision`; source head `cc34e8bfba834d53503c6b0ee54a57f03ed5531a`.
- Adds scalar `FCVT Sd, Dn` narrowing (binary64 to binary32) and `FCVT Dd, Sn` widening (binary32 to binary64).
- Runtime conversion is integer-only. Widening is exact for finite values and infinities. Narrowing honors FPCR.RMode and accumulates FPSR.IXC, UFC and OFC for inexact, tiny and overflow cases.
- The implementation supports normal/subnormal values, signed zero, directed overflow results and rounded-to-normal subnormal boundaries. NaNs and FPCR controls other than RMode fail closed until NaN payload/default-NaN, flush-to-zero and synchronous trap semantics are modeled.
- Regression coverage includes exact widening across zeros, subnormals, normals and infinities; narrowing halfway ties, directed rounding, overflow, underflow, randomized finite values against test-only IEEE references, CPU instruction execution, sticky FPSR/PSTATE preservation and transactional NaN rejection.
- The instruction fixtures were assembled for AArch64: `FCVT S0, D1` = `0x1E624020`; `FCVT D2, S3` = `0x1E22C062`.
- Exact-head push workflow #50624577167, independent PR workflow #50624601072 and post-merge staging workflow #50624835850 all passed 479 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report.
- This is Rust static-library CPU work only; it does not establish a complete CPU, Android APK, running Horizon process, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 3.01 — AdvSIMD integer vector ADD/SUB (merged)

- PR #289 merged into `android/accelerated-integration-staging` at `6cf098fad5dff04caad5083392b537dc74a1a013` on 2026-12-20. Feature branch: `rust/phase-3.01-advsimd-add-sub`; source head `7dd9faed2569d212f0216492c665bbf2e3c62307`.
- Adds integer Advanced SIMD three-same `ADD` and `SUB` for 8-, 16-, 32- and 64-bit lanes in Q=1 arrangements, and 8-, 16- and 32-bit lanes in Q=0 arrangements.
- Lane arithmetic wraps modulo the element width. Q=0 writes clear the unused upper 64 bits. The implementation snapshots source lanes before writing the destination so Vd may legally alias Vn or Vm.
- Reserved Q=0 with 64-bit lanes is rejected transactionally. Scalar PSTATE and FPSR are not modified by integer vector ADD/SUB.
- Regression coverage includes 16B/8H/4S/2D and Q=0 lane arrangements, wraparound addition/subtraction, destination aliasing, upper-half clearing, reserved-arrangement rejection and PSTATE/FPSR preservation.
- Instruction fixtures were assembled for AArch64 and inspected: `ADD V0.16B,V1.16B,V2.16B` = `0x4E228420`; `SUB V18.4S,V19.4S,V20.4S` = `0x6EB48672`; Q=0 forms include `0x0E228420` and `0x2E2B8549`.
- Exact-head push workflow #50625344258, independent PR workflow #50625430746 and post-merge staging workflow #50625727848 all passed 482 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report.
- This is Rust static-library interpreter work only; it does not establish full AdvSIMD coverage, APK packaging, device execution, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 3.02 — AdvSIMD integer logical AND/ORR/EOR (merged)

- PR #290 merged into `android/accelerated-integration-staging` at `cb2c9025e9b17f72549830d5eed7e91971841b02` on 2026-12-20. Feature branch: `rust/phase-3.02-advsimd-logical-ops`; source head `f7646baf502c177cef6eb2481df1ce978104328c`.
- Adds integer Advanced SIMD three-same `AND`, `ORR` and `EOR` vector operations for Q=1 128-bit and Q=0 64-bit forms.
- Logical execution is a full-width bitwise operation, with Q=0 clearing the unused upper 64 bits. Both source registers are read before the destination write, so Vd/Vn/Vm aliasing is supported.
- PSTATE and FPSR remain unchanged. This phase only covers the three selected logical opcodes; other AdvSIMD logical forms are not claimed.
- Regression coverage includes Q=1 and Q=0 AND/ORR/EOR, upper-half clearing, destination aliasing, raw bit-pattern correctness and PSTATE/FPSR preservation. AArch64 assembly fixtures were inspected: AND Q=1 `0x4E221C20`, ORR Q=1 `0x4EA51C83`, EOR Q=1 `0x6E281CE6`, and Q=0 forms `0x0E2B1D49`, `0x0EAE1DAC`, `0x2E311E0F`.
- Exact-head push workflow #50626262551, independent PR workflow #50626331201 and post-merge staging workflow #50626623876 all passed 484 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification and migration-readiness report.
- This is a narrow Rust AdvSIMD interpreter slice only; it does not establish full NEON/AdvSIMD coverage, APK packaging, device execution, Switch-game compatibility or Nothing Phone 3a performance.


## Phase 3.03 — AdvSIMD integer BIC/ORN (merged)

- PR #291 merged into `android/accelerated-integration-staging` at `1fa4c4880c334f079790189f6c8a5b622561a57f` on 2026-12-20. Feature branch: `rust/phase-3.03-advsimd-bic-orn`; source head `5d8f24ca9e8f6a4e299b2703ce52361d4a93092f`.
- Adds AdvSIMD three-same vector `BIC` and `ORN`, retaining AND/ORR/EOR. Supports Q=1 128-bit and Q=0 64-bit forms; Q=0 clears the high 64 bits. Source registers are snapshotted before destination writes.
- Tests cover exact Q=0/Q=1 results, upper-half clearing, destination aliasing with Vd=Vn and Vd=Vm, and PSTATE/FPSR preservation.
- AArch64 fixtures were generated by Clang integrated assembler: BIC Q=1 `0x4E621C20`, ORN Q=1 `0x4EE51C83`, BIC Q=0 `0x0E681CE6`, ORN Q=0 `0x0EEB1D49`; alias fixtures `0x4E621C21` and `0x4EE51C85`.
- Exact-head push workflow #50627183535, independent PR workflow #50627217403, and post-merge staging workflow #50627419029 all passed 486 Rust tests (0 failed), host static-library build, Android ARM64 static-library cross-build, artifact verification, and migration-readiness report.
- Android static-library SHA-256 reported by staging CI: `818f1da0df107170825841014391eca8f19a531c90728e47b783e85abdf8bd5d`. This is not an APK/device test and does not establish Switch-game compatibility or Nothing Phone 3a performance.


## Phase 3.04 — AdvSIMD integer BSL/BIT/BIF (merged)

- Feature branch: `rust/phase-3.04-advsimd-bit-select`, based on staging checkpoint `1fa4c4880c334f079790189f6c8a5b622561a57f`.
- Extends the existing three-same vector logical decoder with BSL (original Vd bits select Vn vs Vm), BIT (insert Vn where Vm is 1), and BIF (insert Vn where Vm is 0).
- Reads Vd, Vn and Vm before writing the destination, preserving the architectural destructive-destination semantics and legal aliasing.
- Supports Q=1 128-bit and Q=0 64-bit byte-vector forms; Q=0 clears the upper 64 bits.
- Regression tests cover all three operations in Q=0/Q=1, deterministic bit patterns, upper-half clearing, PSTATE/FPSR preservation, and destination aliasing.
- Clang integrated assembler fixtures verified: BSL Q=1 `0x6E621C20`, BIT Q=1 `0x6EA51C83`, BIF Q=1 `0x6EE81CE6`, BSL Q=0 `0x2E6B1D49`, BIT Q=0 `0x2EAE1DAC`, BIF Q=0 `0x2EF11E0F`; alias cases `0x6E621C21`, `0x6EA51C85`, `0x6EE81CE8`.
- PR #292 merged into `android/accelerated-integration-staging` at `8b576ea71517b6e6cf9d3a2d3cc748d68b494906` on 2026-12-20. Exact-head push workflow #50627776223 and independent PR workflow #50627819697 both passed 488 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification, and migration-readiness. Post-merge staging workflow #50628008629 also passed all gates with 488 tests (0 failed). Android ARM64 static-library SHA-256: `818f1da0df107170825841014391eca8f19a531c90728e47b783e85abdf8bd5d`.
- This narrow interpreter increment does not establish complete AdvSIMD support, APK packaging, device execution, Switch-game compatibility or target-device performance.


## Phase 3.05 — AdvSIMD byte-wise NOT/RBIT (merged)

- Feature branch: `rust/phase-3.05-advsimd-byte-unary`, based on staging checkpoint `8b576ea71517b6e6cf9d3a2d3cc748d68b494906`.
- Adds byte-vector `NOT` (also disassembled as the MVN alias) and `RBIT` to the Rust AArch64 interpreter.
- Supports Q=1 128-bit and Q=0 64-bit arrangements. Q=0 writes clear the upper 64 bits. The source is read before the destination write, so Vd=Vn is supported.
- RBIT reverses the bit order independently within each 8-bit byte; it does not reverse byte order.
- Regression coverage includes NOT/RBIT Q=0/Q=1, deterministic byte patterns, Q=0 upper-half clearing, PSTATE/FPSR preservation, and destination aliasing.
- Clang integrated assembler fixtures verified: NOT Q=1 `0x6E205820`, NOT Q=0 `0x2E205862`, RBIT Q=1 `0x6E6058A4`, RBIT Q=0 `0x2E6058E6`; alias forms `0x6E205821`, `0x6E6058A5`.
- PR #293 merged into `android/accelerated-integration-staging` at `42bbe8ceebce471f430ded29cbee7bd443aefc16` on 2026-12-20. Exact-head push workflow #50628268205 and independent PR workflow #50628301339 both passed 490 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification, and migration-readiness. Post-merge staging workflow #50628516574 passed the same gates and 490 Rust tests (0 failed). Android ARM64 static-library SHA-256: `818f1da0df107170825841014391eca8f19a531c90728e47b783e85abdf8bd5d`.
- This is a narrow Rust AdvSIMD interpreter increment, not complete NEON coverage, APK/device validation, commercial Switch-game compatibility, or Nothing Phone 3a performance evidence.


## Phase 3.06 — AdvSIMD byte-wise CNT population count (merged)

- Feature branch: `rust/phase-3.06-advsimd-cnt`, based on staging checkpoint `42bbe8ceebce471f430ded29cbee7bd443aefc16`.
- Adds vector `CNT` to count the set bits in each 8-bit vector element, producing a byte result from zero through eight.
- Supports Q=1 128-bit and Q=0 64-bit forms. Q=0 clears the upper 64 bits. The source is snapshotted before writing Vd, preserving Vd=Vn.
- Reserved nonzero size encodings are not matched and continue to fail closed without changing PC, destination, PSTATE or FPSR.
- Regression coverage includes Q=0/Q=1 byte counts, deterministic bit patterns, destination aliasing, upper-half clearing, status-register preservation and rejection of all three reserved size encodings.
- Clang integrated assembler fixtures verified: CNT Q=1 `0x4E205820`, CNT Q=0 `0x0E205862`, alias fixtures `0x4E205821` and `0x0E2058A5`.
- PR #294 merged into `android/accelerated-integration-staging` at `36fe0fd25e4580d6237260467a7931e2db92015b` on 2026-12-20. Exact-head push workflow #50628822681 and independent PR workflow #50628862552 both passed 493 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Post-merge staging workflow #50629075299 also passed all gates with 493 tests (0 failed). Android ARM64 static-library SHA-256: `818f1da0df107170825841014391eca8f19a531c90728e47b783e85abdf8bd5d`.
- This is a narrow Rust AdvSIMD interpreter increment, not complete NEON coverage, APK/device validation, commercial Switch-game compatibility or target-device performance evidence.


## Phase 3.07 — AdvSIMD vector CLZ/CLS (merged)

- PR #295 merged into staging at `165e603c65c2978df9d1b0aa921064e04ae0a2e1`. An initial test attempt found an oversized 144-bit literal in a `u128` fixture; it was corrected to 128 bits and an unused test binding removed.
- Corrected exact-head push workflow #50629828213 and independent PR workflow #50629833655 both passed 496 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Post-merge staging workflow #50630088124 also passed 496 tests (0 failed) and all required gates.
- Adds AdvSIMD CLZ/CLS for 8-, 16- and 32-bit lanes in Q=0/Q=1 forms. Reserved 64-bit arrangements fail closed.
## Phase 3.08 — AdvSIMD byte reversal REV16/REV32/REV64 (merged)

- PR #296 merged into staging at `421b62bfa1dd89987743d27544e13c2fd4799492`.
- Exact-head push workflow #50630525836 and independent PR workflow #50630578363 both passed 499 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Post-merge staging workflow #50630783375 also passed 499 tests (0 failed) and all required gates.
- Adds REV16/REV32/REV64 over all 12 valid Q=0/Q=1 arrangements, with aliasing, upper-half clearing, reserved-form rejection and PSTATE/FPSR regressions.

## Phase 3.09 — Selected EL0 system-register access (merged)

- PR #297 merged into `android/accelerated-integration-staging` at `602c69e71884e9cfa05864b5f184679771efbbea` on 2026-12-20.
- Adds MRS/MSR NZCV, FPCR and FPSR while retaining MRS/MSR TPIDR_EL0 and MRS TPIDRRO_EL0. NZCV writes update only PSTATE[31:28]; FPCR/FPSR transfer their 32-bit architectural values; XZR operands use X-register semantics.
- Privileged or unmodeled system-registers remain unsupported and fail closed. There is no general EL/CPACR/system-access-trap model. This is not a complete exception-delivery model.
- Exact-head push and independent PR workflows passed Rust-core validation, host static-library build, Android ARM64 cross-build and migration-readiness. Post-merge staging workflow #50632164858 also completed successfully.

## Phase 3.10 — AArch64 SVC syndrome and return-context capture (merged)

- PR #298 merged into `android/accelerated-integration-staging` at `0c7e3a2256853f4d141ae2e1b68e642d546e3b64` on 2026-12-20.
- Adds ELR_EL1, SPSR_EL1 and ESR_EL1 fields to the Rust AArch64 guest context.
- Executing SVC records ELR_EL1 as the next instruction PC, SPSR_EL1 as the modeled pre-exception PSTATE, and ESR_EL1 with EC=SVC64 (0x15), IL=1 and ISS[15:0]=the SVC immediate.
- Preserves the existing `CpuExit::SupervisorCall` host/HLE handoff and PC-after-SVC behavior. The deterministic two-SVC regression verifies saved-field refresh and clone/restore persistence.
- Exact-head push workflow #50632862693 and independent PR workflow #50632909273 passed the Rust suite, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Post-merge staging workflow #50633086759 also passed all gates.
- Scope remains bounded: no vectored EL1 entry, CurrentEL/PSTATE mode transition, VBAR_EL1, ERET, or general synchronous/asynchronous exception model. This is CPU-interpreter groundwork, not a complete Horizon SVC dispatcher, APK/device validation, Switch-game compatibility or target-device performance evidence.

## Phase 3.11 — Rust Horizon SVC dispatch policy (merged)

- PR #300 merged into `android/accelerated-integration-staging` at `d9dbca4c506f4da7088e069c5d3bc00fd2c01d35` on 2026-12-20.
- Adds `rust/peanuts-graphics-core/src/horizon_svc.rs` and exports it from the Rust static library. The module provides an evidence-gated unique 16-bit SVC registry, typed x0-x7/PC/SP/PSTATE/thread context, explicit dispatch dispositions, and candidate-context commit/rollback.
- The base registry deliberately enables only source-verified ExitProcess (0x07) and ExitThread (0x0A). Synchronization, events, handles, arbitration and other process-owned SVCs remain unregistered until process/session/scheduler semantics exist.
- The service IDs are cross-checked against this repository's SVC definition macro and the ExitProcess64 / ExitThread64 implementations.
- Handler errors use `Result`; the module does not claim panic recovery under the Rust static-library `panic=abort` profiles. Candidate changes are discarded for Unsupported/Invalid/error outcomes.
- The module snapshots state only when it receives an actual `CpuExit::SupervisorCall`. It is not yet connected to a production guest-process/SVC execution loop. No C++ implementation or new native adapter was added. The project-wide Rust-only migration remains incomplete.
- Exact-head push workflow #50633789170 and independent PR workflow #50633807238 passed Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Post-merge staging workflow #50634007546 also passed all gates.
- This is a bounded dispatch-policy foundation, not a complete Horizon SVC set, kernel scheduler, complete emulator, APK/device validation, Switch-game compatibility or target-device performance evidence.

## Phase 3.12 — CPU-to-Rust-SVC dispatch integration (merged)

- PR #301 merged into `android/accelerated-integration-staging` at `d3e4d150a299ce42bfbad71a3636d3a973b48c27` on 2026-12-20.
- Adds `run_guest_slice_with_svc_dispatch` in `rust/peanuts-graphics-core/src/horizon_svc.rs`. It executes one bounded AArch64 CPU slice, recognizes only an actual `CpuExit::SupervisorCall`, snapshots the guest call context and dispatches through the Rust SVC registry.
- CPU x0-x7, PC, SP and PSTATE are copied back only for commit dispositions (Handled, Blocked, ThreadExit and ProcessExit). Unsupported and Invalid/error outcomes preserve the interpreter state at the SVC trap. The original CpuExit is retained, and non-SVC exits do not invoke the dispatcher.
- Five deterministic integration regressions cover a handled synthetic service, source-verified ExitProcess/ExitThread, unsupported service, handler-error rollback, and a budget-only non-SVC exit. The handled case also checks preservation of unrelated CPU state (x8+, FPCR/FPSR, vector state and SVC exception registers).
- Exact-head push workflow #50634678443 and independent PR workflow #50634705220 passed Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Post-merge staging workflow #50634901871 also passed all gates.
- This connects the interpreter slice to the Rust policy module but is not yet a process/thread scheduler, full Horizon SVC implementation, IPC layer or Android runtime connection. It does not establish a complete emulator or device performance/compatibility.

## Phase 3.13 — Rust guest process/thread session (merged)

- PR #302 merged into `android/accelerated-integration-staging` at `952efb202a0d79bf942e1ce2303d20d905a64e82` on 2026-12-20.
- Adds `rust/peanuts-graphics-core/src/guest_process.rs` and exports it from the Rust core/self-check.
- The Rust session owns the sparse `GuestMemory`, binds the address space to one nonzero process owner, tracks a generation across create/reset, and controls Created -> Loading -> Ready -> Running/Stopping/Stopped/Faulted transitions.
- Thread records own cloneable `A64State` snapshots, lifecycle state (Initialized/Ready/Running/Blocked/Exited/Faulted), priority/core metadata, and last CPU exit. Priority bounds 0..63 and four virtual cores are cross-checked against the repository's Horizon thread SVC ABI.
- Adds checked thread registration/removal, initialized-thread start, single execution-owner admission, context save/update, block/wake, terminal fault handling, stop/confirm-stop, committed SVC disposition application and guarded address-space release after terminal quiescence.
- Each thread record receives a monotonic session-local incarnation. Reusing a numeric thread ID after removal/reset cannot inherit an earlier scheduler ticket or saved CPU state; exhaustion fails closed rather than wrapping.
- Unsupported/Invalid SVC results do not commit candidate guest-context mutations. ThreadExit and ProcessExit are reflected in the saved lifecycle state; ProcessExit stops sibling records.
- Eleven original lifecycle regressions plus two incarnation regressions cover owner binding, state ordering, thread identity/priority/core validation, single-running-thread admission, block/wake, SVC outcomes, fault terminality, shutdown quiescence, address-space release and generation/incarnation reset.
- Initial exact-head push/PR attempts failed because the self-check was called as a module function while exposed as `GuestProcessSession::abi_self_check`. That call was corrected on the feature branch. Exact-head push workflow #50637773052 and independent PR workflow #50637778712 passed Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Post-merge staging workflow #50641214739 passed the same validation gates on merge commit `952efb2`.
- This is process/session bookkeeping, not a full Horizon kernel or scheduler. It does not implement priority selection, affinity scheduling, preemption/timers, synchronization/handle objects, APK/device validation, game compatibility or target-device performance.

## Phase 3.14 — Rust cooperative guest scheduler (merged)

- PR #303 merged into `android/accelerated-integration-staging` on 2026-12-20 at `012714e1da6c67662360271ccc1d2e4e05b82b08`. Feature branch: `rust/phase-3.14-cooperative-scheduler`; base staging was `952efb202a0d79bf942e1ce2303d20d905a64e82`.
- Adds `rust/peanuts-graphics-core/src/guest_scheduler.rs`, exports it from `lib.rs`, and includes its invariant check in the Rust core startup self-check.
- Implements a single-host-thread cooperative FIFO round-robin policy with bounded 16-entry maintenance turns, ticketed cancellation with checked non-wrapping ticket allocation, process-generation reset, monotonic thread-incarnation checks, and per-thread Rust `A64Cpu` context/reservation ownership.
- Runs at most one bounded AArch64 interpreter slice for a selected thread. Slice-budget exhaustion rotates that thread to the FIFO tail; nonzero SVCs are returned as a kernel-service boundary unless a caller supplies the verified Rust dispatcher. Only committed Handled results requeue automatically; Blocked and ThreadExit are not requeued; ProcessExit stops the process and clears queued work; unsupported/invalid services are returned as rejection without implicit requeue; CPU faults are terminal.
- Adds 17 deterministic scheduler regressions for invalid/duplicate admission, zero-budget non-mutation, FIFO/context preservation, ticket cancellation and exhaustion, thread-ID reuse, bounded tombstone cleanup (including when no runnable entries remain), process generation reset, SVC boundary/commit/rejection, ExitThread, ExitProcess, blocked threads, interpreter faults and ABI bounds. The process lifecycle tests add two monotonic-incarnation/exhaustion regressions (13 process-session tests total).
- Initial CI on an earlier feature head exposed two fixture errors (one-instruction mapping after a reset PC advance, and a second thread beginning on the same ExitThread SVC). Both fixtures were corrected. Exact-head push workflow #50642376445 and independent PR workflow #50642380959 passed on corrected head `e68fc5ac955f36f5e005ad9a058ff2fa590349fd`, each with 548 Rust tests passed, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. ARM64 static-library SHA-256: `f6e44a46ace7e1f4d9a5234d8f00fb883e9d0529581a1cedfc38e3ef2795a10a`.
- Post-merge staging workflow #50642592823 passed on exact merge commit `012714e...`: Rust runtime validation and migration-readiness jobs both succeeded, including 548 Rust tests, host static-library build, Android ARM64 cross-build and artifact verification.
- The CI pipeline described above validates the Rust core/static library; it is not the legacy C++ native regression suite, full Gradle APK/lint build or a device test. No local Cargo run, APK build, physical Nothing Phone 3a test, commercial Switch-game compatibility or native-resolution/native-FPS performance is claimed.
- The scheduler is intentionally **not** Horizon KScheduler: no priority policy, affinity enforcement, timer preemption, timeout semantics, priority inheritance, per-core scheduling or parallel host execution. It does not yet provide process-owned synchronization wait queues or CreateThread/StartThread SVC wiring.

## Phase 3.15 — Rust process-owned typed handle table (merged)

- PR #304 merged into `android/accelerated-integration-staging` at `18376193979a920c1588c8b36f3f850d574b4941` on 2026-12-20. Feature branch: `rust/phase-3.15-process-handle-table`; base staging was `81e996405353efbfc3f4e0e45aae3561ba4d2cd7`.
- Adds `rust/peanuts-graphics-core/src/guest_handles.rs` and exports it through `lib.rs` and the Rust core startup self-check.
- Implements a fixed 1024-slot single-owner handle table with the Atmosphère-compatible 32-bit layout: bits 0..14 index, bits 15..29 nonzero linear ID, bits 30..31 reserved zero. Initial allocations descend from slot 1023; removal pushes a slot to the free-list head for LIFO reuse.
- Implements typed Event/Process/Session/Thread object identities, typed Process/Thread resolution, duplicate aliases, individual close/remove, reference counts, ascending-slot thread lookup, capacity failure, reserved/stale/zero-value rejection and deterministic reset. Reset invalidates open handles but preserves the next linear ID as a documented host safety extension; the ABI still wraps after all 32767 nonzero generations, and numeric handle reuse after the full cycle is tested rather than hidden.
- Thread objects capture the Rust session's monotonic thread incarnation; process objects capture process ID plus session lifecycle generation. Numeric IDs recycled by the session cannot make an old open handle point to a replacement object.
- Integrates the table into `GuestProcessSession`: thread/process handle registration, duplicate/close, typed resolution, lookup, handle count, reset cleanup, and deferred thread-record reclamation while any alias for that exact thread incarnation remains open.
- Adds 14 deterministic handle-table regressions and five process-session integration regressions for thread/process ownership, duplicate/close, thread reclamation guard, ID reuse, reset and process-generation semantics.
- Initial feature CI revealed one test-fixture mismatch: a timeslice-yielded thread was expected to be Exited. The regression was corrected to use a committed ExitThread SVC while a sibling remains Ready. Corrected exact-head push workflow #50643806877 and independent PR workflow #50643812288 passed on `2496207e0a7cc04abdc1684594a4ee0466a7cc88`, each with 567 Rust tests passed, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. ARM64 static-library SHA-256: `07bb4f333e4f06cf2d5d08359273afe972fe5fb384e753a8bcc5df5185fbb169`.
- Post-merge staging workflow #50644005543 passed on exact merge commit `1837619...`: Rust runtime validation and migration-readiness jobs both succeeded, including Rust tests, host static-library build, Android ARM64 cross-build and artifact verification.
- This CI validates the Rust core/static library. It does not establish legacy C++ native regression completion, full Gradle APK/lint build, physical-device execution, commercial Switch-game compatibility or native-resolution/native-FPS performance.
- This phase intentionally does not implement kernel wait queues, event signaling, reserved pseudo-handles, current-thread/current-process pseudo-handles, synchronization objects, StartThread/CreateThread SVC integration, Android title launch or a full Horizon kernel handle-table clone. It migrates typed handle ownership and ABI indexing only.

## Phase 3.16 — Rust StartThread SVC integration (merged)

- PR #306 merged into `android/accelerated-integration-staging` at `65a5d7fa50257596526ed6ef08e1d2a6ed52d6c0` on 2026-12-20. Feature branch: `rust/phase-3.16-start-thread-svc-rebased`; verified base staging was `d76cee25b63a20f7b317bf1dbced6933e649aa13`. Earlier PR #305 was closed as superseded; do not resume it.
- Native source contract was checked in `app/src/main/cpp/guest_thread_svc_handlers.h` and `guest_process_executor.h`: StartThread SVC ID `0x09`; resolve the process-owned typed thread handle; Success is `0`, InvalidHandle is `0xE401`, InvalidState is `0xFA01`; only an Initialized thread can transition to Ready.
- Adds `GuestThreadStartError` and `GuestProcessSession::start_created_thread_from_handle` with distinct invalid-handle and invalid-state outcomes, plus a narrow rollback method for a just-started child which has not executed.
- Adds `HorizonThreadSvcResult` values, includes the StartThread ID/result mapping in the SVC ABI self-check, and keeps StartThread out of the generic dispatcher registry. Only `run_next_slice_with_process_services` can invoke the process-scoped handler; `run_next_slice_with_services` remains registry-only.
- On StartThread success the scheduler saves the caller's SVC context, starts the initialized child, admits it into the FIFO before re-admitting the caller, and commits x0=0. Invalid/wrong-type/closed/stale handles return x0=0xE401; a valid but already-Ready/non-startable thread returns x0=0xFA01 and is not duplicated in the queue.
- If scheduler ticket/allocation admission fails after a child transition, it rolls the child back, requests process stop and clears scheduler work, avoiding a Ready-but-unadmitted child. An unexpected caller-context commit failure cancels the child ticket, rolls back and stops the process.
- Deterministic tests cover child-before-caller FIFO order and later execution, wrong-type and closed handles, already-Ready InvalidState, generic-dispatch non-interception, ticket exhaustion rollback/terminal cleanup and ABI numeric values.
- PR #306's initial CI had one test-fixture issue (unbound process ID while testing wrong-type handles) and subsequent source review corrected guest result mapping and process-vs-generic dispatch boundaries. The final exact-head push workflow #50645372292 and independent PR workflow #50645377262 passed on `8223d2322d1ff2a066862e249d766fac4f8da849`, each with 574 Rust tests passed, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. ARM64 static-library SHA-256: `96c3b3973c784d3e601883b62cef2d521b75fab879a94f38f6f8ff2b781d29f5`.
- Post-merge staging workflow #50645562771 passed on exact merge commit `65a5d7f...`: Rust runtime validation and readiness jobs both succeeded, including 574 Rust tests, host static-library build, Android ARM64 cross-build and artifact verification.
- This CI validates the Rust core/static library. It does not establish legacy C++ native regression completion, full Gradle APK/lint build, physical-device execution, commercial Switch-game compatibility or native-resolution/native-FPS performance.
- This phase intentionally does not implement CreateThread, synchronization wait queues, event signaling, pseudo-handles, Android title launch or a full Horizon kernel.

## Phase 3.17 — Rust CreateThread preflight/context foundation (merged)

- PR #307 merged into `android/accelerated-integration-staging` on 2026-12-20; squash commit `05b67ee061da30afce4f384466feb2a56cffe585`. Feature branch: `rust/phase-3.17-create-thread-svc`; base was verified staging `2d66f75b160cd6a0055fe1a02c51c79f808f46cf`.
- Adds `rust/peanuts-graphics-core/src/guest_thread_create.rs`, exports it through `lib.rs`, and includes its invariants in the core startup self-check.
- Implements only the pure, testable CreateThread foundation: process thread policy (core mask, ideal core and allowed priority range), ABI-supplied ideal-core sentinel, processor/handle capacity checks, entry/stack address preflight, separately delayed output-handle pointer validation, and initial AArch64 context construction.
- Native C++ source checked: CreateThread SVC ID is `0x08`; result values are Success `0`, InvalidPriority `0xE001`, InvalidCoreId `0xE201`, InvalidHandle `0xE401`, InvalidPointer `0xE601`, InvalidState `0xFA01`, OutOfHandles `0xD201`, OutOfResource `0xCE01`, and LimitReached `0x10801`. Core validation precedes priority validation. The process ideal-core sentinel is supplied by the ABI adapter rather than guessed in this portable layer.
- The initial context builder validates raw four-byte entry alignment and the complete writable 16-byte initial stack frame, aligns stack top down to 16 bytes, preserves the full 32-bit W4 priority before range checking, loads x0 with the argument, x18 with a securely supplied random value with bit 0 set, copies creator FPCR/FPSR, and sets TPIDRRO_EL0 from an injected TLR base aligned to 0x200. No predictable CFI fallback is allowed.
- Adds `GuestThreadCreateMemory` and `GuestThreadEntropySource` contracts. Entropy providers must fail closed; memory validation is read-only and output-handle pointer validation is separate so the eventual service can publish the handle only after child resources are established.
- Adds 18 deterministic tests. Initial CI exposed one output-pointer fixture mismatch (589 passed, one failed); it was corrected before the final head. Final exact-head push #50648663171 and independent PR workflow #50648665065 passed with 592 Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Post-merge staging workflow #50648866033 passed the same Rust/host/ARM64/readiness checks on merge commit `05b67ee...`.
- Explicit limit: this PR does **not** allocate a real guest TLR, acquire/release processor slots, reserve a thread/handle in `GuestProcessSession`, publish the output handle, dispatch CreateThread SVC or perform the complete rollback transaction. It also does not bind policy to authenticated NPDM metadata. These remain explicit integration work.
- CI validates the Rust core/static library. It does not establish legacy C++ native regression completion, a full Gradle APK/lint build, physical-device execution or Switch-game compatibility/performance.

## Phase 3.18 — Rust guest thread resource primitives (merged)

- PR #308 merged into `android/accelerated-integration-staging` as squash commit `4e1c202869680596b907afcfc69db9b05276742c`; feature branch: `rust/phase-3.18-thread-resource-primitives`, based on verified staging `05b67ee061da30afce4f384466feb2a56cffe585`.
- Adds `rust/peanuts-graphics-core/src/guest_thread_resources.rs`: reusable processor-slot IDs with a preallocated free list, plus a TLR ownership ledger with address-space identity/generation checks, reserve-before-allocation, release retry records, retry-only cleanup, terminal release-all, and explicit clear-after-address-space-destruction semantics.
- Adds deterministic fake-provider regressions for slot exhaustion/reuse, zero/invalid capacity, allocation failure cleanup, duplicate reservations, failed-release retry without touching live siblings, terminal retry, stale-generation invalidation, address-space identity mismatch, 256 repeated transient-release cycles, and ABI invariants.
- Exact-head push and independent PR workflows passed 604 Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Post-merge staging workflow #50649900138 also passed all required jobs. ARM64 artifact SHA-256: `1ec0e1d7857386d9ea556e73bca249a6ea944e586d16c0ff32362858e68524f5`.
- The TLR provider was initially an adapter contract; Phase 3.19 below connects it to the Rust guest address space and process-session lifecycle. Phase 3.18 did not create Dynarmic adapters, construct a full thread transaction or dispatch CreateThread.

## Phase 3.19 — Rust GuestMemory TLR allocator and process provider (in progress)

- Branch: `rust/phase-3.19-guest-memory-tlr-provider`, based on post-merge staging `4e1c202869680596b907afcfc69db9b05276742c`.
- Ports the native TLR memory layout into `guest_memory.rs`: 4 KiB committed pages, eight 0x200-byte slots per page, exact native arena bounds, top-down collision-safe page selection, slot-level read/write validation, zero-on-release/reuse, generic unmap/protection rejection and reclamation after the final slot is released.
- TLR allocate/release updates the region write generation so existing AArch64 exclusive-monitor reservations cannot survive slot zeroing/reuse. The native arena layout is included in the crate startup self-check.
- Implements `GuestThreadLocalRegionProvider` for `GuestProcessSession`, with a unique atomic address-space identity and process lifecycle generation. The existing retryable registry can now allocate and release real Rust guest-memory TLRs through this provider.
- Preserves strict stale-resource ownership: a different address-space identity cannot release or discard prior TLR records. They are cleared only after the owner explicitly confirms whole-address-space destruction. Recreated sessions receive new globally unique address-space identities.
- Adds eight deterministic regressions across GuestMemory and GuestProcessSession for page/slot sharing, slot reuse/inaccessibility, zeroing, collision avoidance, protected mappings, invalid/duplicate release, provider ownership identity, and reset/teardown epoch behavior.
- Exact-head push/PR CI has not yet been run for the latest Phase 3.19 branch. No PR or merge has been created; no complete CreateThread service integration is claimed.

## Next implementation priorities

- Finish Phase 3.19 with exact-head Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness, then merge and verify post-merge staging only when all required checks pass.
- Next, add a process-owned thread-resource transaction that composes processor-slot acquisition, pre-reserved TLR tracking, TLR allocation, adapter/processor ownership, typed handle registration and complete rollback; retain pending TLR leases if release fails.
- Then wire actual CreateThread SVC 0x08: authenticated NPDM policy, source-ordered argument validation, secure CFI entropy, Initialized child registration and output-handle publication last.
- Then migrate process-owned synchronization/wait queues and event semantics using source-verified ABI behavior. Continue Horizon sessions/IPC, guest MMU/address-space and executable loading, then Maxwell/NVN-to-Vulkan. Preserve Nothing Phone 3a constraints and make no unmeasured performance claims.

