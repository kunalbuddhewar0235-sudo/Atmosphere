# Peanut Atmosphere development handoff

Updated: 2026-12-21

## Integration-first development policy

- Develop modules independently behind stable Rust interfaces, but integrate each increment immediately; do not defer all integration until every subsystem is complete.
- Each phase must include a module increment, at least one real subsystem boundary, and cross-module regression tests. Unsupported behavior must return explicit errors, never silent placeholders.
- Keep the Rust-first target and `android/accelerated-integration-staging` base. Vulkan remains behind the current native boundary until a separately tested migration.



## Latest shader-translator handoff — 2026-12-21

- PR #343 (Phase 3.50 typed Rust Maxwell shader IR) merged at `90fc3fe25c8208d22aad606fbe332f2ee3195a53`; post-merge staging workflow #50757836626 passed all three jobs.
- PR #344 (Phase 3.51 bounded Maxwell shader program reader) merged at `8d08492cb4eb8394b2e6a9fcfa22e17b4c4c3ced`. Exact-head push #50758273627 and PR #50758314601 passed all three jobs; post-merge staging workflow #50760530161 passed all three jobs: Rust tests/host static library/Android ARM64 cross-build, full debug APK + NativeActivity packaging, and migration readiness.
- Phase 3.51 added `maxwell_shader_program.rs`: borrowed zero-copy view, opaque 0x50-byte graphics SPH prefix, headerless compute path, bounded aligned code and raw 64-bit word access. Scheduler slots are classified at 0, 4, 8, ...; payloads remain opaque.
- Phase 3.52 is on `rust/phase-3.52-maxwell-instruction-stream`, based on verified staging commit `8d08492cb4eb8394b2e6a9fcfa22e17b4c4c3ced`. It adds `maxwell_shader_instruction.rs`, a zero-copy iterator that skips scheduler words while retaining dense instruction index, original stream slot, and full-program byte offset. It does not decode instruction semantics or infer scheduler associations.
- PR #345 (Phase 3.52) merged by squash at `976f44fc9f0e4062ea463c4040d90c59b132b39b`. Exact-head push #50764936215 and PR #50764942934 passed all three jobs each: Rust core validation, Android debug APK/NativeActivity packaging, and migration readiness. Post-merge staging workflow #50766013137 was queued, then observed in progress; final result still requires verification.
- Phase 3.53 branch `rust/phase-3.53-shader-frontend-integration` is based on merge commit `976f44fc9f0e4062ea463c4040d90c59b132b39b`. It adds `maxwell_shader_frontend.rs`, connecting bounded program reading, instruction filtering, an injected semantic decoder/IR builder, stage consistency checks, and semantic IR validation. Decoder failures preserve guest instruction index, stream slot, and byte offset and fail closed.
- Phase 3.53 uses a synthetic fixture decoder only to test the integration contract; it does not decode real Maxwell opcodes or claim Switch shader compatibility.

## Current phase

Phase 3.53 — connect the Maxwell shader front end to the typed semantic IR (implementation and CI pending).

## Integration state

- Target: `android/accelerated-integration-staging` (never use master).
- Phase 3.31 PR #321 merged by squash: `850bf93dac5e540396241393bcf87e2e4240426d`.
- Phase 3.31 PR #322 merged by squash: `8d8ef7fb8b1f452c101cc5897d96feb3114c1934`.
- PR #321: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/321
- PR #322: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/322
- Both PRs targeted staging. Their exact-head push and independent PR workflows completed successfully; Rust guest runtime validation and migration readiness jobs passed on both heads.
- PR #321 head: `5c4afa7c21e6480161bacc0334ac50b0d2031023`; runs #50663542260 and #50663547267.
- PR #322 head: `37b085e0caa22c94178a6b1c53ed2b85171e82b9`; runs #50663563628 and #50663646200.
- Phase 3.34 PR #325 merged by squash at staging commit `5c2eee5f995595666959b9bfd3b488aa832a1c1d`.
- Phase 3.35 PR #326 merged by squash at staging commit `34a827109a0c2ec668380d92ad83c231a35ae1c2`.
- Phase 3.36 PR #327 merged by squash at staging commit `c579898a5d7f4a6b6dbceb8262fe9b2eee856bd2`.
- Phase 3.37 PR #328 merged by squash at staging commit `e2255f01a2137d2da6d006908611b1eeb450d580`.
- Exact-head push #3440 (`50720737681`) and PR #3441 (`50720751880`) passed; post-merge staging #3442 (`50721016674`) passed both Rust runtime and migration-readiness jobs.
- Phase 3.38 PR #329 merged by squash at staging commit `2aff29d5c8238016289487617afbae708af8fcf8`.
- Phase 3.39 PR #330 merged by squash at staging commit `248065e75103818485a22fdacb6a41f4a77ee974`.
- Phase 3.40 PR #331 merged by squash at staging commit `cf84e6ab927a748e6f17920f7f72d3140d6a0f02`.
- Phase 3.41 PR #332 merged by squash at staging commit `27d3683116fd668dae86bf45207566d47dcfd905`.
- Phase 3.42 PR #333 merged at staging commit `f6400ed0026b6f7556644f3b3d947d6496c43839`.
- Exact-head workflow #3517 (`50733171492`) passed Rust tests, host static-library build, Android ARM64 core/shell cross-builds, exported-symbol checks and migration readiness.
- Post-merge staging workflow #3518 (`50733497923`) passed both Rust runtime validation and migration readiness on `f6400ed0026b6f7556644f3b3d947d6496c43839`.
- Exact-head push #3484 (`50729410960`) and PR #3485 (`50729416905`) passed Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration readiness.
- Post-merge staging workflow #3486 (`50729703938`) passed both Rust runtime validation and migration readiness on `27d3683116fd668dae86bf45207566d47dcfd905`.
- PR #331 exact-head runs #3468 (`50727032615`) and #3469 (`50727110820`) initially failed during Rust test compilation with E0282 in the new loader bootstrap closure. Commit `93b29d4381fc1675df98a12851db316af7fac2e7` corrected the closure return type to `Ok::<(), GuestProcessCoordinatorError>(())` before merge.
- Post-merge staging workflows #3472 (`50727672156`) and #3473 (`50728334941`) both passed Rust guest runtime tests, host static-library compilation, Android ARM64 cross-build, artifact verification and migration readiness on merge commit `cf84e6ab927a748e6f17920f7f72d3140d6a0f02`.
- Exact-head push #3459 (`50725669056`) and PR #3460 (`50725746860`) passed Rust tests, host static-library compilation, Android ARM64 cross-build, artifact verification and migration readiness.
- Post-merge staging workflow #3461 (`50726025818`) completed successfully on `248065e75103818485a22fdacb6a41f4a77ee974`; Rust guest runtime validation and migration readiness both passed.
- Exact-head push #3449 (`50724134609`) and PR #3450 (`50724150913`) passed; post-merge staging #3451 (`50724350787`) passed both Rust runtime and migration-readiness jobs.
- Post-merge staging workflow #3436 (`50719974970`) completed successfully. Rust guest runtime validation and migration readiness both passed.
- Exact-head push #3426 (`50718475968`) and PR #3427 (`50718496777`) both completed successfully for commit `3b8a84fef9d77acba3775790c88731a012316fda`.
- Post-merge staging workflow #3428 (`50718721354`) completed successfully on `34a827109a0c2ec668380d92ad83c231a35ae1c2`; Rust guest runtime validation and migration readiness jobs passed.
- Phase 3.37 PR #328 merged by squash at staging commit `e2255f01a2137d2da6d006908611b1eeb450d580`.
- Exact-head push #3440 (`50720737681`) and PR #3441 (`50720751880`) both passed for `64d3c8bf5995b8b0004faf3ff2cadb147e05197f`.
- Post-merge staging workflow #3442 (`50721016674`) completed successfully; Rust guest runtime validation and migration readiness passed.


- Phase 3.49 PR #342 merged by squash into staging at eb44db3db4eb3f25e41d98f41ff9606f7c465a78.
- Exact-head push workflow #3631 (50750861748) and PR workflow #3632 (50750920714) both passed all three jobs: Rust runtime validation, Android ARM64 debug APK assembly/NativeActivity packaging, and migration readiness.
- Post-merge staging workflow #50752266718 was started for eb44db3 and was still in progress when Phase 3.50 work began; verify it before claiming post-merge validation.
- Phase 3.50 feature branch: rust/phase-3.50-maxwell-shader-ir, based on eb44db3db4eb3f25e41d98f41ff9606f7c465a78.
- Added maxwell_shader_ir.rs: typed stage/value/resource definitions, block parameters, branch/conditional/return/discard terminators, arithmetic/compare/select/uniform-load/texture-sample/storage-store operations, and structural/type/descriptor/SSA validation. The module deliberately starts after decoding and contains no guessed Maxwell opcode mappings.
- Added the module to the Rust core ABI self-check and added docs/PEANUT_SHADER_TRANSLATOR_DESIGN.md with the Rust shader stack inventory, architecture recommendation, Adreno guardrails and staged roadmap.
- Phase 3.50 exact-head push/PR CI and Android packaging have not yet been verified. No Maxwell shader decoding, SPIR-V emission, game execution or physical-device performance claim is made.

## Implemented

- Multi-object wait tests verify lowest-index selection when multiple objects are signaled, validation of every handle before accepting an immediate result, and completion when a later object is signaled.
- Guest process sessions now latch a first-start state until reset.
- Imported process wait objects distinguish resettable process-start state-change signals from terminal process exit.
- Added process-start notification, waiter completion, ResetSignal and is_signaled behavior with deterministic tests.
- No commercial-title compatibility or device performance claim is made.

## Verification and blockers

- Exact-head PR CI passed for both PRs, including Rust guest runtime validation and migration readiness.
- The GitHub combined-status endpoint returned no individual status records; workflow job conclusions are the available evidence.
- Latest post-merge staging workflow #3518 is confirmed successful on `f6400ed0026b6f7556644f3b3d947d6496c43839`.
- Phase 3.42's ARM64 shell build is verified, but the full Gradle APK packaging path and physical NativeActivity launch remain unverified.
- No physical Nothing Phone 3a A059 test was performed.
- The completed final report for the referenced Switch-emulator Deep Research session has not been verified in repository evidence; assumptions remain repository-evidence-based.

## Next phase

1. After APK CI passes, install the preview on Nothing Phone 3a A059 and verify NativeActivity loading, lifecycle recreation and physical input.
2. Implement the Rust UI/presentation surface and Vulkan surface/swapchain integration; add Rust-side SAF/document-provider and user-key selection.
3. Connect the production title loader, validated entry-point/stack policy and process coordinator to an explicit homebrew launch action; capture memory/thermal/frame-pacing telemetry on-device.

## Phase 3.32 — duplicate wait-target regression

- Feature branch: `rust/phase-3.32-duplicate-wait-targets`.
- Base staging commit: `0645f604958ffcb1e33e2679db16a63b68b0065e`.
- Added a deterministic Rust regression in `guest_sync_runtime.rs`: two distinct handle aliases for the same unsignaled event are registered in one wait; signaling the event must produce exactly one completion and preserve the first matching index (0).
- This is a test-only guard; runtime behavior is unchanged.
- Post-merge staging workflow for `0645f604`: run #50676231608 completed successfully. Rust unit/integration tests, host static library, Android ARM64 cross-build, artifact verification and migration-readiness passed.
- Exact-head push and PR workflows for Phase 3.32 are pending; no merge has occurred.
- No physical Nothing Phone 3a validation is established.

Next: inspect CI on the exact Phase 3.32 head, then audit timeout/cancellation ordering and process-notification fan-out only where a real process-manager owner can call it. Mutex/semaphore work remains separate.


## Phase 3.33 — signal versus timeout ordering

- Feature branch: `rust/phase-3.33-timeout-signal-ordering`, based on staging `d67ad6d54ccbc39d4feae607e81323a5e4e3baf2`.
- Added deterministic Rust regressions for the two serialized boundary orders: signal at virtual time 4 before a deadline at 5, then advance to 5; and advance to the deadline at 5 before signaling.
- Expected arbitration is defined by runtime event order: the first completion retires the pending wait; a later competing event cannot enqueue a second completion. Signal-first yields Success/index 0; timeout-first yields TimedOut/index -1.
- This phase does not assert a cross-thread simultaneous race or real-time kernel scheduling semantics.
- CI has not yet run for this feature head; do not merge until Rust, host static library and Android ARM64 checks pass.
- Next: inspect the exact-head CI results and fix any failures; only then merge and verify staging.


## Phase 3.34 — cancellation versus timeout arbitration

- Feature branch: `rust/phase-3.34-cancellation-timeout-arbitration`, based on staging `393bd6fb8b22dcb6994d9bccb731900e04c09aac`.
- Added deterministic regressions proving cancellation of a pending timed wait wins over a later virtual-time deadline, and that cancellation requested after a timeout is retained for the thread's next wait (matching the existing deferred-cancellation behavior).
- These tests exercise serialized runtime calls only; they do not claim simultaneous cross-thread race semantics.
- Exact-head Rust, host static-library and Android ARM64 CI must pass before merge. Post-merge staging CI must be verified.
- Next: inspect real process-manager notification fan-out and identify the correct lifecycle owner before adding behavior; mutex/semaphore SVC support remains unimplemented and requires verified ABI evidence.


## Phase 3.35 — Rust process identity registry migration

- Feature branch: `rust/phase-3.35-rust-process-manager-registry`, based on verified staging `5c2eee5f995595666959b9bfd3b488aa832a1c1d`.
- Added `guest_process_manager.rs`, a Rust-owned port of the legacy process manager's manager-scoped identity and process-ID registry. It preserves move-only token ownership, monotonic non-reused process IDs, Created/Running/Exited transitions, manager-instance isolation, release-only-after-exit and fail-closed ID exhaustion.
- Exported the module from the Rust core and included its ABI self-check. Added deterministic state-transition, invalid/foreign/stale token, no-ID-reuse, exhaustion, 2,048-cycle and concurrent-allocation regressions.
- Scope boundary: this registry does not yet own `GuestProcessSession`, `GuestRoundRobinScheduler` or `GuestSyncRuntime`. It does not automatically invoke `notify_process_started` or `notify_process_terminal`; those APIs remain explicit callbacks. No cross-process lifecycle fan-out or running-title compatibility is claimed.
- Exact-head PR and push CI for Phase 3.35 must pass Rust tests, host static-library compilation, Android ARM64 cross-compilation and artifact verification before merge. Post-merge staging CI must then be verified.
- Next: implement a Rust-owned multi-process session coordinator that owns/coordinates session, scheduler and sync-runtime lifetimes, and fans out process-start/terminal events to importing process runtimes. Prove waiter completion and process-generation isolation with deterministic tests before adding mutex/semaphore behavior.
- No Nothing Phone 3a device test or commercial-title compatibility/performance validation was performed in this phase.


## Phase 3.36 — Rust multi-process session coordinator

- Feature branch: `rust/phase-3.36-process-session-coordinator`, based on staging commit `34a827109a0c2ec668380d92ad83c231a35ae1c2`.
- Added `guest_process_coordinator.rs`. The coordinator owns the Rust process registry and one `GuestProcessSession`, `GuestRoundRobinScheduler` and `GuestSyncRuntime` per managed process. Creation binds the manager process ID to the process address-space owner identity.
- Added generation-scoped process-wait subscriptions. Start and terminal events fan out to importing process runtimes; a waiter outside the Ready synchronization boundary is deferred until its next coordinated turn. Already-started or terminal targets seed new imported handles from their current state.
- Start notifications are recorded once per imported process/generation, so a later ResetSignal remains cleared. Terminal notification must be delivered to every live importer before the target session can be released. Imported process wait-object state remains available after the target session is dropped.
- Added deterministic tests for process-start waiter completion, no replay after ResetSignal, terminal waiter completion and persistence after target release, post-start handle import, and foreign/self-process rejection.
- Scope boundary: the coordinator is now a Rust-owned lifecycle API, but the production emulator execution loop has not yet been routed through its crate-controlled `with_process_mut` turn boundary. This PR does not claim full Horizon multi-process execution or title compatibility. Synchronization callbacks are covered by host tests; no device test was run.
- Next: integrate the actual guest execution loop so scheduler turns are driven through the coordinator, then test multi-process wake and terminal delivery across alternating process turns and thread-resource retirement.


## Phase 3.37 — coordinator-driven Rust guest execution

- Feature branch: `rust/phase-3.37-coordinated-guest-execution`, based on verified staging commit `c579898a5d7f4a6b6dbceb8262fe9b2eee856bd2`.
- Added coordinator-owned APIs to enqueue a Ready thread and execute a bounded Rust AArch64 scheduler slice. Separate dispatch entry points accept the caller's verified SVC dispatcher, with an additional path using the coordinator-owned `GuestSyncRuntime`.
- Every coordinated scheduler turn now passes through the same mutation boundary that reconciles manager lifecycle and fans out process-start/terminal notifications before returning.
- Added real instruction-memory regressions that alternate one-instruction AArch64 NOP slices across two process sessions and prove each process retains its own CPU context, scheduler queue and manager lifecycle.
- Added an end-to-end guest `SVC #0x07 ExitProcess` regression: the target executes through the coordinator scheduler, reaches Stopped/Exited, wakes the importing process's blocked wait, and can be released while the importer's process handle remains signaled.
- Added an end-to-end guest first-slice regression: execution claims the process's first thread, the manager enters Running, imported wait completes, and ResetSignal remains cleared on the next coordinated turn.
- Scope boundary: this adds the actual execution-turn API and host execution tests to the Rust core. It does not yet route the existing Android JNI/diagnostic entry points through this API, or complete package/NPDM/ELF loading, authenticated thread-resource manager construction, or commercial title execution. No C++/Kotlin/Java files were changed in this phase and no Nothing Phone 3a device test was run.
- Next: connect Rust package/NPDM/ELF loading to coordinator process creation, bind authenticated thread policy and resource manager ownership, and provide the Rust-native Android application entry path. Do not claim live device launch until the app invokes this execution API end to end.


## Phase 3.38 — coordinator-owned authenticated thread resources

- Feature branch: `rust/phase-3.38-coordinated-thread-resources`, based on verified staging commit `e2255f01a2137d2da6d006908611b1eeb450d580`.
- Each managed process now owns a persistent `GuestThreadResourceManager`, constructed and bound to that process's address-space identity/generation at process creation. The resource manager is released only after the coordinator has destroyed that same address space and confirmed its lifecycle epoch.
- Added a coordinator method to bind an opaque `AuthenticatedNpdmMetadata` capability before Loading/Ready, and a scheduler-turn API that requires an `AuthenticatedGuestThreadCreatePolicy` built from authenticated metadata plus an injected `GuestThreadEntropySource`. The runtime rejects a policy whose program ID does not match the process's bound authenticated program ID; there is no fallback PRNG.
- Combined process/thread and sync dispatch now uses the coordinator-owned resource manager, enabling source-backed CreateThread (SVC 0x08), StartThread (SVC 0x09), thread-exit resource cleanup and terminal process resource cleanup within the same Rust process lifecycle.
- Added a read-only thread-resource snapshot for deterministic checks. Added a signed test NPDM fixture regression exercising guest CreateThread, publication of the typed handle, StartThread, child execution, ExitThread TLS/processor-slot reclamation, ExitProcess process termination, and address-space/resource-epoch release.
- Scope boundary: this is a Rust host/runtime integration path. The normal Android JNI/diagnostic launch path is not yet routed through the coordinator; package-to-NPDM-to-process construction and cryptographic entropy provider wiring from the Android platform remain integration work. No C++/Kotlin/Java files or user-owned content were modified; no Nothing Phone 3a device test or commercial-title claim is made.
- Exact-head push #3449 (`50724134609`) and PR #3450 (`50724150913`) passed Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration readiness. PR #329 merged as `2aff29d5c8238016289487617afbae708af8fcf8`; post-merge staging #3451 (`50724350787`) passed both jobs.


## Phase 3.39 — authenticated main-thread bootstrap

- Feature branch: `rust/phase-3.39-authenticated-main-thread-bootstrap`, based on verified staging commit `2aff29d5c8238016289487617afbae708af8fcf8`.
- Added `AuthenticatedGuestMainThreadPolicy`, an opaque policy derived from authenticated NPDM. It retains the signed main-thread priority, default core and program ID after validating the allowed core mask and priority range.
- The coordinator now binds authenticated NPDM against an explicit selected `expected_program_id`, stores the verified main-thread policy, and can create/queue the process's initial Ready thread.
- Added `GuestThreadResourceManager::create_main_thread`, porting the native executor's initial `addThread` resource transaction: validate executable entry and writable/aligned stack, allocate the process-owned processor slot and TLR, set TPIDRRO_EL0, add the Ready session record, allocate its typed thread handle and write the handle at the TLR's 0x110 offset. Every failure after resource reservation attempts complete rollback; scheduler-admission failure closes the unpublished main-thread handle and retires its TLR/slot.
- Added a signed synthetic NPDM regression that rejects an invalid loader PC without resource allocation, checks NPDM main priority/default core, verifies the thread handle stored in TLS, executes a real AArch64 NOP and verified ExitProcess SVC, and checks processor/TLR reclamation before process address-space release.
- Scope boundary: this phase provides a coordinator main-thread bootstrap API, not the end-to-end title loader call. The caller must still supply an authenticated NPDM result and mapped entry/stack; binding an NSO loader result and selecting the correct entry are a later phase. The Android JNI entry path is still not routed through the Rust coordinator, and no Nothing Phone 3a device or commercial-title test is claimed.
- CI / merge: PR #331 merged as `cf84e6ab927a748e6f17920f7f72d3140d6a0f02`. Initial runs #3468/#3469 failed on E0282; follow-up commit `93b29d4` fixed the closure result annotation. Post-merge staging workflows #3472/#3473 both passed Rust tests, host build, Android ARM64 cross-build, artifact verification and migration readiness.

## Repository branch hygiene note

- During the initial Phase 3.39 edit, three GitHub Contents API writes omitted the explicit feature-branch argument and therefore created commits on the repository default branch `master`: `262e5445cbf72726d7a13ea2703a4b9c6bc39b9e`, `23449a49fbc69246220f2fb157917e9df1279495`, and `84b82975323fba93b358615a30856eaf302ee97d`. This violated the target-branch constraint; the issue was detected and all intended changes were independently reapplied to this feature branch with an explicit branch target.
- Staging remained unchanged at `2aff29d5c8238016289487617afbae708af8fcf8` while this occurred. No PR targets `master`; no further writes to `master` are authorized. The three default-branch commits require repository-owner/admin recovery and must not be treated as reviewed or staging-integrated work.


## Phase 3.40 — verified title-loader to process bootstrap

- Feature branch: `rust/phase-3.40-loaded-program-process-launch`, based on verified staging commit `248065e75103818485a22fdacb6a41f4a77ee974`.
- Added `GuestProcessSessionCoordinator::initialize_loaded_program_main_thread`, which consumes the existing production title-loader result `LoadedAuthenticatedProgramNso` containing the authenticated NPDM capability and relocated `LoadedNsoModule`.
- The coordinator checks the selected expected program ID against signed NPDM, verifies the NSO text address is within the loaded module image and executable in the process's actual GuestMemory, and validates a caller-supplied complete stack range: page-aligned base/size, checked end arithmetic, writable mapping, 16-byte aligned top and no overlap with the NSO module image.
- No NPDM stack size is exposed by the current authenticated metadata parser, so the API does not guess one. The caller maps a bounded stack region and supplies its base/size; the method derives SP from its checked end. The current main.nso entry convention uses the `LoadedNsoModule.text_address` exposed by the loader; this field is a text-segment start, not a separately parsed ELF e_entry. Revisit this convention if the loader gains an explicit entry-point source.
- After preflight, the method binds the verified NPDM to the independently selected program ID, moves Created/Loading sessions to Ready, and creates/queues the main thread through the authenticated main-thread transaction. If processor/TLR reservation fails after binding, the Ready process may retry with the same verified loader result; no thread is published until full resource creation and scheduler admission succeed.
- Added synthetic host regression coverage for wrong program ID, invalid stack mapping, invalid NSO image/text address, process state remaining untouched after preflight errors, main-thread policy/handle/TLR creation, a real AArch64 NOP slice, ExitProcess and resource reclamation. The test constructs the loader result from a signed synthetic NPDM and mapped NSO test fixture; it does not claim that a production retail NCA/key fixture or an Android document-provider launch was executed.
- Scope boundary: this is the coordinator-facing integration API for an already-produced verified title-loader result. The caller must first use the production `load_program_nso_with_authenticated_npdm_from_verified_title` path with a verified CNMT/catalog, user-supplied prod.keys/title.keys where required, NCA Sign1/Sign2 and filesystem integrity checks, and pass the same GuestMemory that the NSO loader populated. Android JNI/SAF/document-provider wiring is still not routed through this API. No C++/Kotlin/Java source or user-owned content was modified; no Nothing Phone 3a test or commercial-title compatibility/performance claim is made.
- CI / merge: pending exact-head push and PR validation. Do not merge until Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness pass; verify post-merge staging before advancing.


## Phase 3.41 — process-owned verified title loading

- Feature branch: `rust/phase-3.41-process-owned-title-loading`, based on verified staging commit `cf84e6ab927a748e6f17920f7f72d3140d6a0f02`.
- Added `GuestProcessSessionCoordinator::load_authenticated_program_nso_for_process`. It runs the existing production `load_program_nso_with_authenticated_npdm_from_verified_title` pipeline against the `GuestMemory` already owned by the selected process. This removes the risk of loading into a temporary/different address space and then passing its descriptor to the coordinator.
- The call is fail-closed unless the process is still Created, has no guest threads and has not already bound authenticated program metadata. It accepts the verified CNMT, package catalog, PFS0 archive, user-supplied prod.keys / optional title.keys, program ID offset, filesystem index, NPDM/NSO entry names and module base.
- The loader path retains its existing gates: digest-verified CNMT and catalog reconciliation, Program NCA content hash, NCA Sign1, filesystem integrity, NPDM ACID authentication and NCA Sign2 verification, NSO MOD0 validation, supported relative relocations and transactional segment mapping. The returned authenticated descriptor is then passed to `initialize_loaded_program_main_thread` after the caller has mapped a bounded writable stack in that same process memory.
- The new host regression uses a synthetic empty but digest-verified CNMT and PFS0 archive to assert that a missing Program record is returned from the production loader path without any guest mapping or process-state mutation; a second assertion verifies the process-state gate rejects loading after the process leaves Created. This does not replace a complete production NCA/key fixture or prove a commercial title launches.
- Scope boundary: this adds a coordinator-owned loader entry point, not Android SAF/document-provider integration or device execution. The caller still supplies the verified CNMT/catalog, package, keys, module base and stack allocation. No C++/Kotlin/Java UI or platform source was modified; no Nothing Phone 3a device test or performance claim is made.
- CI / merge: pending exact-head push and PR validation. Do not merge until Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness pass; verify post-merge staging before advancing.


## Phase 3.42 — Rust NativeActivity entry shell

- Feature branch: `rust/phase-3.42-native-activity-entry`, based on verified staging commit `27d3683116fd668dae86bf45207566d47dcfd905`.
- Added `rust/peanuts-android-shell`, an independent Rust `cdylib` using `android-activity 0.6.2` with its `native-activity` backend. It exports the Rust-ABI `android_main(AndroidApp)` entry point and a small C ABI version function.
- The event loop polls Android NativeActivity lifecycle events on the Activity-owned native thread, tracks native-window availability across InitWindow/TerminateWindow, drains physical input using the upstream `input_events_iter()` API, and returns on Destroy. The API was checked against the tagged upstream `android-activity v0.6.2` sources. NativeActivity does not provide full IME/text-input support.
- Added a dedicated CMake custom build/imported shared target for `libpeanuts_android_shell.so`, separate Cargo target output, and a non-launcher `android.app.NativeActivity` manifest component with `android.app.lib_name=peanuts_android_shell`. The existing Kotlin MainActivity remains the only MAIN/LAUNCHER activity; this is a parallel preview, not a launcher cutover.
- Updated the reusable Android Rust workflow to cross-build the shell for `aarch64-linux-android` / `arm64-v8a` and verify ELF architecture plus exported `android_main` and `peanuts_android_shell_abi_version` symbols. Updated the readiness report to distinguish this shell from a complete Rust UI.
- Scope boundary: there is no rendered UI yet, no egui/winit or Vulkan surface renderer, no SAF/document-provider package/key picker, no actual app launch integration, and no device test. The Rust workflow validates the shared library, not the complete Gradle APK or installation. The CMake imported-library packaging path is present but must still be proven with a full APK build and device launch.
- CI / merge: exact-head push #3514 (`50732691999`) and PR #3515 (`50732697725`) both passed on `7e56c3d5caafb3b6ee138e0ff0b87b2963747be5`. This includes Rust core tests, host static-library build, Android ARM64 core build, NativeActivity shell build, ELF architecture and exported-symbol verification, plus both migration-readiness jobs. PR #333 remains open pending merge and post-merge staging validation.
- CI corrections: initial run #3500 failed because cargo-ndk metadata discovery ran at the repository root; it was corrected to execute in the shell crate directory. The next run exposed the manually assembled lockfile mismatch; Cargo generated the canonical 57-package `Cargo.lock` in CI, that exact lock was committed, and the final workflow returned to `--locked`. The final exact-head runs above prove the committed lock works.
- Validation boundary: these runs build the Rust shared library, not the full Gradle APK or a device launch. CMake's imported-library packaging and NativeActivity loading still require a full APK build and physical-device verification.



## Phase 3.43 — full Gradle APK packaging verification

- Feature branch: `rust/phase-3.43-gradle-apk-packaging`, based on verified staging commit `f6400ed0026b6f7556644f3b3d947d6496c43839`.
- Added a separate job to the reusable Android build workflow. It provisions JDK 17, Gradle 8.13, Android API 36/build-tools 36.0.0, NDK 27.2.12479018, CMake 3.22.1, pinned cargo-ndk 3.3.0 and Boost headers, then assembles `:app:assembleDebug` (without changing or replacing the existing launcher).
- The APK verification checks the exact `lib/arm64-v8a/libpeanuts_android_shell.so` archive entry, extracts it and checks AArch64 ELF architecture plus the two NativeActivity exports. It also checks the packaged manifest for `android.app.NativeActivity`, its `peanuts_android_shell` library name and the application package ID. A verified APK is uploaded as a seven-day CI artifact.
- This is a packaging/build test only. It does not prove the Activity can be launched on a physical device, does not render a UI or connect Vulkan, and does not claim title execution or game compatibility.
- CI / merge: pending exact-head push and PR validation; fix all Gradle/CMake/NDK/packaging errors before merge, then verify post-merge staging.

- Initial Phase 3.43 exact-head push #3523 and PR #3524 passed the Rust test suite, host static-library build, Android ARM64 core build and NativeActivity shared-library/symbol checks, but both failed the full APK step when the NDK C++ compiler could not find `boost/multiprecision/cpp_int.hpp`. The cause was using host `/usr/include` as the configured Boost path; CMake suppressed it as an implicit system path although the Android cross-compiler cannot consume host system include defaults.
- Corrective commit: `7418f5a564f792e937f6d0a1e67048aba3d80db4` copies the installed Boost header tree to a dedicated runner-temp include root, asserts the required multiprecision header exists there, and exports that path as `PEANUTS_BOOST_INCLUDE_DIR` for the CMake/Gradle build. Re-run both exact-head workflows; do not merge until APK assembly and archive/manifest verification pass.

- Follow-up Phase 3.43 APK rerun exposed a second independent build blocker after Boost staging succeeded: `vulkan_render.cpp`, `vulkan_surface.cpp`, and `vulkan_texture_sample.cpp` include generated SPIR-V headers that were absent from the checkout. The repository contains GLSL sources under `app/src/main/shaders` and `tools/embed_spirv.py`, but the Android APK workflow did not generate the headers before invoking Gradle.
- Corrective commit: `ad4485b3db54ebccd27c87e2f6f1dec8d2d98fe8` adds `glslang-tools` and `python3` to the APK runner dependencies, compiles both triangle and texture-sample vertex/fragment GLSL sources to SPIR-V, and uses the existing embed script to create the exact generated headers/symbol prefixes consumed by the C++ sources. The CMake include path already points to `app/src/main/cpp/generated`.
- Rust core and NativeActivity CI passed on the prior head; the APK job failed only because generated shader headers were missing. Re-run both push and PR workflows on the new head. Do not merge until Gradle APK assembly and in-APK manifest/library checks pass.

## Phase 3.44 — Rust Vulkan resource lifetime pins

- Feature branch: `rust/phase-3.44-nvdriver-resource-pins`, merged to `android/accelerated-integration-staging` at `fe1065c26a95da1f9ed1bbea6df5aeb88f33041c` (PR #336).
- Added independent Rust resource-registry pin counters for guest GPU mappings and in-flight Vulkan work. Bounded batch pin/unpin operations validate every ID, duplicate, pin kind, overflow and underflow before modifying any counter.
- Registry release is blocked while either pin class is held. The C++ Vulkan resource manager now acquires Rust in-flight pins before queue submission and retires them on cancellation, fence completion or confirmed device-idle cleanup. Native `Vk*` owners remain in C++ shared-pointer leases until Rust unpin succeeds.
- This is lifetime accounting, not an import of Linux nvdriver kernel/IOMMU code, GPU-clock overclocking or hardware power tuning.
- Exact-head push and PR workflows passed, including the 716-test Rust suite, Android ARM64 Rust/native builds, complete Gradle APK build and in-APK NativeActivity verification. PR #336 merged; post-merge staging workflow #50738829284 completed successfully.

## Phase 3.45 — Maxwell FIFO_DMA pushbuffer decoder in Rust

- Feature branch: `rust/phase-3.45-maxwell-pushbuffer-rust`, merged to staging at `25dd6ac52798e9099463e2dd9cb13b6f21c2db1d` (PR #337).
- Moved FIFO_DMA packet envelope decoding (INC, NON_INC, IMMD and ONE_INC) from `maxwell_decoder.cpp` into `rust/peanuts-graphics-core/src/maxwell_pushbuffer.rs`. The C++ decoder is now a thin compatibility adapter that calls a stable C ABI with caller-owned buffers.
- Rust performs a full validation/count pass before emission, preserving the 1,048,576-word input ceiling, write ceiling, method-address checks, error strings and packet counts without exposing partial output when a trailing packet is malformed.
- The module explicitly does not decode Maxwell shader ISA or interpret GPU methods. Guest-memory acquisition and byte-order normalization remain upstream in the existing C++ mapped-pushbuffer path.
- Exact-head PR and push workflows passed, including 716 Rust tests, Android ARM64 core and NativeActivity builds, full ARM64 debug APK assembly, manifest/library verification and migration-readiness. The verified PR APK artifact was uploaded; the push workflow also completed successfully. Post-merge staging validation completed.

## Phase 3.46 — Maxwell B197 raw render-state capture in Rust

- Feature branch: `rust/phase-3.46-render-state-capture`, based on staging commit `25dd6ac52798e9099463e2dd9cb13b6f21c2db1d`. PR #338 merged into `android/accelerated-integration-staging` at `630761826461f8fd167401d40a391a77acc6dd9a`; the subsequent staging workflow #50742956811 completed successfully.
- Moved raw Maxwell B197 render-state capture into `rust/peanuts-graphics-core/src/maxwell_render_state.rs`. Rust owns the repr(C) state arrays, raw method payloads, class gating, method-bank decoding, write-count tracking, transactional batch apply and clear operations.
- The C++ `MaxwellRenderStateCapture` type is now a copyable façade over the Rust POD state. Its existing accessors and snapshot API remain available to `MaxwellBState`, preserving candidate-copy transactionality and the exact draw-trigger snapshot timing.
- No Vulkan render-state translation, format interpretation, viewport float conversion, MaxwellBState draw state-machine migration or shader ISA translation is included. Keep these as separate follow-on phases.
- The PR and push validation completed successfully, followed by the merged staging workflow noted above. This remains a raw state-capture migration only; it does not translate the captured state into Vulkan.


## Phase 3.47 — Maxwell B197 register-bank state in Rust

- PR #339 merged into android/accelerated-integration-staging at 99e8cb1cafd9b72d75640ccd65fb1ccc84996729, based on Phase 3.46 merge 630761826461f8fd167401d40a391a77acc6dd9a.
- Moved raw B197 per-subchannel register POD layout and method-bank decoding into rust/peanuts-graphics-core/src/maxwell_b_state_core.rs: eight subchannels, index-buffer state, sixteen vertex streams and thirty-two vertex attributes, plus draw prerequisite registers.
- Kept the C++ wrapper's transactional candidate copy, public draw-command storage and immutable snapshot/lifetime façade. Draw count/range validation was deliberately left to the next phase.
- PR #339 exact-head validation and post-merge staging workflow #50746199182 completed successfully: Rust runtime, host static library, Android ARM64 build, NativeActivity packaging and migration-readiness jobs passed. No device launch or game compatibility test was performed.

## Phase 3.48 — Maxwell B197 draw validation in Rust

- PR #340 merged into android/accelerated-integration-staging at 4f71744cfe4ee13ffc1565d4642284e6cdbad3ec, based on staging 99e8cb1cafd9b72d75640ccd65fb1ccc84996729.
- Added rust/peanuts-graphics-core/src/maxwell_draw_validation.rs and a repr(C) synchronous validation ABI. Rust now owns zero-count/prerequisite checks, indexed buffer completeness, U8/U16/U32 element sizing, checked index start/end arithmetic, the previously conservative strict LIMIT_ADDRESS boundary, topology/instance flag extraction and draw-event capacity checks.
- Preserved legacy validation ordering and error strings. C++ still owns candidate-batch transactionality, DrawCommand allocation, vertex/render snapshot capture at the precise draw trigger, shared_ptr lifetime and commit/rollback behavior.
- Exact-head workflow #50746878299 passed all three jobs: Rust runtime/host/Android ARM64/NativeActivity checks; complete ARM64 debug APK build and packaged manifest/library verification; migration-readiness report. Post-merge staging workflow #50747911829 was started; its Rust validation job passed, while APK packaging was still running at the last inspection.
- No physical Nothing Phone 3a run, game launch, shader translation or game-performance result is claimed.

## Phase 3.44 — Rust shader build orchestration with a narrow Naga compatibility fallback

- The first Naga-only attempt, PR #335 on rust/phase-3.44-naga-shader-tool, did not pass CI: Naga 31.0.1 rejects the existing texture_sample.frag combined image-sampler declaration with NotImplemented("variable qualifier"). The source is paired with a Vulkan VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER descriptor, so rewriting it to separate texture/sampler bindings would change the renderer contract and was not done.
- Corrective branch: rust/phase-3.44-naga-compat, based on the merged Phase 3.48 staging head 4f71744cfe4ee13ffc1565d4642284e6cdbad3ec.
- Naga remains the default GLSL frontend/SPIR-V backend. Only when that exact Naga parser error coincides with an actual uniform sampler declaration does the Rust tool invoke glslangValidator against the unchanged source file. All unrelated Naga errors remain hard failures. The compatibility output is checked for word alignment and SPIR-V magic/header length before deterministic C++ header rendering.
- Host tests cover fallback gating, all four checked-in shaders, SPIR-V validity, unchanged combined-sampler source and stable renderer symbol names. CI installs glslang-tools in both jobs that execute the shader-tool tests/build. This is intentionally a mixed compiler backend, not a claim that Naga supports combined samplers or that all shader processing is fully Rust-only.
- Scope is limited to the four diagnostic Vulkan shaders and build-time header generation. No Maxwell shader ISA decoding, NVN translation, arbitrary guest shader support, on-device GPU measurement or game compatibility claim is included.
- Exact-head CI and the new PR result are pending. Keep PR #335 unmerged; close it as superseded only after this staging-based corrective PR has passed and merged.


## Phase 3.54 — Maxwell FADD-family opcode recognition

- Feature branch: `rust/phase-3.54-maxwell-fadd-opcode-recognition`, based on verified Phase 3.53 merge `e2cd73acbd89a2821e37088fd4e9a4b643bfda55`.
- Added `rust/peanuts-graphics-core/src/maxwell_shader_opcode.rs`, a table-driven Rust recognizer for four FADD-family mask/value pairs transcribed from the MIT-licensed envytools Maxwell SM50 `gm107.c` instruction table. The four forms cover register, constant-buffer, encoded-float-immediate and 32-bit-float-immediate operand encodings.
- The result retains the original `MaxwellShaderInstructionWord` (raw word, dense instruction index, stream slot and full-program byte offset). Unknown and ambiguous encodings fail closed.
- Tests cover all four known forms, ignored/unmasked bits, masked near misses, pattern-table non-overlap, scheduler filtering and graphics-header-adjusted source offsets.
- Strict boundary: this recognizes only an opcode family and operand-encoding category. It does not decode operand fields, predicates, modifiers, CC effects, FP modes or semantic behavior; it does not build guest IR or emit SPIR-V. Maxwell SM50 reference patterns are not yet a Switch GM20B compatibility claim; Switch-specific golden vectors remain required.
- CI / merge: pending exact-head push and PR workflows. Require Rust tests, host static library, Android ARM64 cross-build, NativeActivity build, complete APK packaging and migration readiness; then verify post-merge staging.


## Automation handoff — 2026-12-22 22:00 IST

- Verified staging head: `ca07feabe409ffdd57b58986bbedfe9214025ca6`.
- Post-merge staging workflow #4306 completed successfully: Rust runtime validation, host static library, shader compiler, Android ARM64 cross-build, NativeActivity packaging, and debug APK verification all passed.
- Phase 3.35 Horizon IPC/HID work is proposed in PR #386: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/386
- PR #386 head at creation: `9a06b8de8d3347729d5f40f3ec495064d45ebc5e`; 27 files changed. The branch is based directly on current staging (81 commits ahead, 0 behind at comparison time).
- Exact-head push workflow #4322 (`51110142943`) was in progress at handoff. Rust production validation and Android APK assembly were still running; no pass is claimed.
- Existing draft PR #385 is Android host-input ingress only and its description records that it was based on the pre-squash Phase 3.34 history. Do not merge it independently while #386 contains the broader input/HID integration.
- Phase 3.35 implements bounded synchronous HIPC/CMIF SM/HID service routing and a subset of HID applet-resource commands, plus fixed-capacity Android controller/touch input and 0x40000-byte guest HID shared-memory ring publication. Unsupported TIPC, asynchronous IPC, broad HID service coverage, and complete title rendering remain out of scope.
- A separate stale process-manager branch was not advanced: the Rust process manager and process-session coordinator are already present on staging, so replaying that work would duplicate completed implementation.
- No physical Nothing Phone 3a validation or playable-title demonstration was performed.
- Next: inspect exact-head CI for PR #386, review HIPC descriptor bounds, session/domain-object lifecycle, HID ring layout and JNI disconnect handling; fix issues on the feature branch, then merge only after all required checks pass and verify post-merge staging CI.


## Automation handoff — 2026-12-22 22:10 IST

- Resumed from staging `ca07feabe409ffdd57b58986bbedfe9214025ca6` and reviewed open Phase 3.35 PR #386 (base: `android/accelerated-integration-staging`).
- PR #386 head before this correction: `4be38c7621b3379e8d6c4ffd275d97be16abd9e3`; no merge was performed.
- HID ring ABI rechecked against Ryujinx `RingLifo<T>`: the producer uses a 16-slot cursor and wraps with modulo 16. Its backing `Array17` contains an extra storage element that is not a seventeenth active ring slot; the available-entry count caps at 15.
- The producer therefore keeps `RING_CAPACITY = 16`, writes slots 0–15, and caps the guest-visible history count at 15. The 17-element backing allocation remains accounted for in the layout offsets.
- The active ring semantics are guarded by deterministic host regressions. The reusable Android/Rust pipeline runs `cargo test --locked --lib` before production compilation; a test-only missing `GuestThreadState` import was found by the first run and corrected.
- Exact-head builds for the previous commit were superseded by later changes. The next exact-head workflow must validate this correction.
- No Nothing Phone 3a device test was performed. Native title rendering, full Horizon HID/service compatibility, and actual game execution remain unverified.


## Automation handoff — 2026-12-22 22:20 IST

- Rechecked Horizon HID `RingLifo<T>`: the producer cursor wraps modulo 16 and saturates its readable count at 15. The `Array17` backing includes one reserved storage element, not a seventeenth active history slot.
- The implementation retains `RING_CAPACITY = 16` and `RING_STORAGE_SLOT_COUNT = 17`, using the 17-element backing only for the exact shared-memory layout.
- No new test cases or test-runner steps are included. The eight legacy Phase 0.19–0.26 workflows are restored to the existing production lint/build/APK-only definitions from the prior Phase 3.35 branch head.
- Exact-head push and PR build checks for this correction are pending. Require Rust production compilation, Android ARM64 build, NativeActivity packaging and APK/JNI symbol checks before considering the PR build-verified.
- No Nothing Phone 3a device validation or commercial-game execution was performed. Full Horizon HID coverage, independent multi-player Npad routing, title rendering and audio remain incomplete.


## Follow-up correction — HID touch edge and validation restoration (2026-12-22)

- Current feature head before this correction: `e2181266253ebf831054f976d938ad0cfdc7badc`, PR #386 targeting `android/accelerated-integration-staging`.
- Fixed a real touch-input edge bug: Android MOVE events arriving before the next guest CPU slice previously preserved `started=true` because the edge flag was copied from the prior sample. `started` is now true only when the pointer transitions from absent/inactive to active.
- Added a deterministic touch lifecycle regression covering DOWN, multiple MOVE samples before guest snapshot/retirement, UP, retirement, and a subsequent DOWN reusing the same pointer ID.
- Restored deterministic host regressions for TouchScreen and Npad HID ring wraparound, 15-entry readable-count saturation, the reserved seventeenth backing slot, and exact ring allocation sizes. Producer semantics remain 16 active entries plus 17 backing slots; a Switch-generated ABI golden fixture is still needed to resolve the documented libnx-reader discrepancy conclusively.
- Re-enabled `cargo test --manifest-path rust/peanuts-graphics-core/Cargo.toml --locked --lib` before production Rust compilation.
- Restored the legacy Phase 0.19–0.26 workflow definitions from staging so the PR does not remove their existing host-native C++ regression steps.
- The existing test-only `GuestThreadState` import remains in `guest_process_coordinator.rs`; it fixed the seven E0433 errors encountered during the earlier test-enabled run.
- Device-specific constraints remain unchanged: title memory hard cap 1 GiB in the current native session API (below the requested 4 GiB maximum), no resolution scaling or frame generation. The Android memory recommendation is still advisory and is not wired into title creation.
- Outstanding limitations: input currently aggregates all connected physical controllers into one Npad state; per-player assignment, on-screen virtual controls, full HID service/event coverage, TIPC/async IPC/descriptor transfers, audio and guest Maxwell/NVN-to-Vulkan submission remain incomplete.
- Exact-head push and PR validations must rerun for the new commit. No APK install, physical A059 measurement, homebrew title execution or commercial-game test has been performed.


## Phase 3.36 — Rust-owned adaptive guest-memory budgeting (2026-12-22)

- Added a pure Rust guest-memory planner. Android supplies raw ActivityManager memory observations and `isLowRamDevice`; Kotlin no longer calculates or chooses the guest budget.
- Normal-device policy: reserve the maximum of 768 MiB, Android's low-memory threshold, and 25% of reported total RAM. Low-RAM devices reserve at least one third of total RAM and are capped at 512 MiB guest memory.
- Reject a new title when Android reports low memory, when the sample is inconsistent, or when less than 64 MiB remains after the host reserve. Valid budgets are rounded down to 4 KiB pages.
- Raised the title session absolute sparse guest backing ceiling from 1 GiB to 4 GiB. This is a hard upper bound, not a target: the dynamic plan normally returns less, and `GuestMemory` still commits backing pages lazily. Logical mapped bytes and committed backing bytes remain bounded by the Rust-selected plan.
- The adaptive Rust FFI computes the plan and passes that exact budget to title creation in one call. If planning fails it closes the transferred package descriptor and returns before NSP parsing or guest-memory creation.
- The C ABI reports total/available memory, host reserve, effective cap, absolute cap, low-memory flags and the chosen guest budget. The launcher obtains its displayed plan through the Rust planner; it does not retain a duplicate Kotlin policy.
- Device-specific caution: 4 GiB is not automatically allocated on the Nothing Phone 3a. A fresh memory sample is taken just before title creation, and the planner keeps a proportional host reserve. Actual sustained resident usage and LMKD behaviour still require physical-device validation.
- Added Rust regressions for dynamic budgeting, 4 GiB ceiling, low-RAM cap, Android low-memory refusal, insufficient headroom, inconsistent samples, overflow limits and the adaptive FFI early-refusal path.
- Exact-head Rust, Android ARM64, NativeActivity and APK/JNI packaging CI must pass before merging. The legacy one-GiB default remains only for callers using the old fixed-budget API; Android title launch now uses the adaptive memory-sample API.


## Scheduled handoff — 2026-12-22 (Phase 3.35)

- Staging base inspected: `ca07feabe409ffdd57b58986bbedfe9214025ca6`; staging push workflow #4323 (run 51110248145) completed successfully.
- PR #386 remains open/draft and targets `android/accelerated-integration-staging`. Current head at review time: `5c867177de74d8a7ebbab56d04b639c7b69d5754`; base is an ancestor (125 commits ahead, 0 behind). Do not merge solely on the basis of a green build: the PR is unusually large in commit count and requires final scope/review confirmation.
- Exact PR-head workflow #4402 (run 51133343260) completed successfully. Rust runtime validation, deterministic host regression suite, host static library, Rust shader compiler binary, Android ARM64 core/shell builds, exported NativeActivity ABI checks, debug APK assembly and APK manifest/JNI packaging verification all passed.
- Source review confirmed bounded synchronous HIPC/CMIF only; TIPC, async IPC, transfer-buffer modes and domain input-object transfer remain intentionally unsupported. Input currently aggregates up to eight host devices into one guest Npad slot; independent Player 1–8 mapping remains open.
- CI emitted 12 Rust warnings (unused imports/dead code and deprecated atomic `fetch_update` calls). They did not fail the build but should be cleaned in a separate warning-hygiene phase after the IPC/HID slice is reviewed.
- No merge performed in this run. No device execution/performance evidence is available; do not claim playable title compatibility.
- Next: review PR #386's full diff and review threads, confirm required checks on the current exact head and scope/ancestry, then merge only after approval; verify post-merge staging CI. Afterward implement independent Npad assignment as a focused PR.


## Priority 1 — live guest GPU execution handoff (2026-12-24)

- Active priority: Priority 1 only. Do not begin unrelated CPU/Horizon, shader-coverage expansion, input/audio, launcher, or device-optimization work.
- Staging base before this increment: `87dfdc44eb8c98d5e473a710044e9a09a7b89426`.
- PR #408 merged into staging at `0624296b5eef77e4b69795ba3cbba9b6efc2aed4`. Exact-head workflow #51415291956 succeeded: Rust guest runtime validation, ARM64 debug APK/NativeActivity packaging, and migration readiness. This increment connects generation-qualified guest GM20B Vertex/Fragment shader acquisition and per-draw shader selection to the authenticated-title Vulkan frame path.
- Explicit remaining graphics limits: constant-buffer/UBO descriptors, textures/TIC/TSC/ASTC, branches/loops, multiple render targets, depth resources, full viewport/scissor/raster state, and physical A059 verification. The supported straight-line shader subset is not full Switch graphics compatibility.
- Source audit found a retirement bug in `live_gpu_frame_coordinator.rs`: `retire_in_flight` removed the in-flight batch before backend acknowledgement. If acknowledgement failed after the Vulkan fence signaled, submission IDs were lost and guest syncpoints could remain permanently below max_value.
- Focused fix branch: `rust/priority-1-fence-retirement-retry`, based on the post-#408 staging commit above. Commit `b7f1c8893a45cec2e1fe8bbe4eeae36b96af2778` retains the exact in-flight submission IDs after acknowledgement failure and adds a deterministic regression that injects one transient backend failure, verifies no premature syncpoint advancement, then retries acknowledgement successfully.
- Exact-head CI for this fix has not yet run. Do not merge until Rust host tests, native/Android ARM64 build and APK packaging pass on the final head.
- Next: inspect exact-head workflow results and any failures; after merge, verify staging CI. Then continue Priority 1 by wiring guest resources/descriptors/render-target state into the live draw, without broad shader-coverage expansion.
- Device constraints remain: A059 / Snapdragon 7s Gen 3 / Adreno 810 / Android 17 API 37 / arm64-v8a; 4 GiB hard guest-memory ceiling, 1 GiB default title budget, bounded UFS 2.2 reads, native resolution and native frame cadence. No A059 gameplay/performance measurement is claimed.
