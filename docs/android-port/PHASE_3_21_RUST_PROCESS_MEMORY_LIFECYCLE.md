# Phase 3.21 — Rust guest process and memory lifecycle

## Scope

Phase 3.21 connects the Rust static ELF loader to a persistent process session,
the cooperative AArch64 scheduler, per-thread architectural state, verified
thread-query SVCs, and terminal memory reclamation. It also connects the
authenticated NSO process-bootstrap path to an owned guest stack, and adds a
constructor joining the Ash Vulkan memory backend to the generation-qualified
Tegra GPU address-space manager.

This phase is a bounded integration milestone. It is not a claim of complete
Horizon OS emulation or commercial Switch title compatibility.

## Guest process memory

`GuestProcessRuntime::from_static_elf` transfers the `LoadedElf.memory`
allocation into `GuestProcessSession` rather than retaining a disposable
address space in the one-shot diagnostic. The session owns the memory for the
lifetime of scheduled slices. Reads and writes go through that process-owned
address space.

The runtime allocates a private 1 MiB stack mapping for each additional guest
thread, validates that live thread stacks do not overlap, and rolls the mapping
back if thread creation or scheduler admission fails. Stack mappings are
unmapped when a thread exits. A process address space cannot be released until
the process is stopped or faulted and the session validates its owner identity.
Faults retain their CPU fault/PC context and transition the process to a
terminal faulted state before cleanup.

The scheduler remains a single-host-thread cooperative scheduler. Per-thread
A64 state and exclusive-monitor state are retained in the scheduler's
thread-incarnation-qualified CPU table; this is not Horizon's preemptive
priority/affinity scheduler.

## Horizon SVC coverage added

- `GetThreadPriority` (0x0C): resolves the typed thread handle, validates the
  guest output pointer, writes the stored 32-bit priority and returns the
  Horizon result code.
- `GetThreadId` (0x25): resolves the typed thread handle, validates the guest
  output pointer, writes the 64-bit thread identity and returns the Horizon
  result code.

Both signatures and identifiers are checked against this repository's
`svc_definition_macro.hpp` and `kern_svc_thread.cpp`. Unsupported SVCs remain
fail-closed. The diagnostic runtime does not claim complete thread services:
authenticated `CreateThread` still requires the NPDM-backed thread resource
runtime, and real scheduling affinity/preemption are not modeled.

The AArch64 interpreter adds the integer MADD/MSUB family for 32-bit and
64-bit operands, including the MUL alias, with wrapping arithmetic and
non-modification of NZCV. Unsupported instruction encodings still fault
explicitly.

## Authenticated NSO bootstrap

The existing package -> NCA -> verified CNMT -> Program NCA -> NPDM -> NSO
path remains the authoritative title-image path. The new
`initialize_loaded_program_main_thread_with_owned_stack` helper maps a fresh
RW stack into the same process-owned `GuestMemory`, then calls the existing
authenticated main-thread policy and scheduler transaction. If bootstrap
fails, it unmaps the stack; if rollback itself fails, it reports an invariant
failure rather than pretending cleanup succeeded.

This does not complete ZBIC decompression, all MOD0 relocations, every
Horizon service, or a commercial title launch. It provides a safer, connected
NSO-to-main-thread bootstrap boundary.

## Vulkan backing ownership

`create_ash_vulkan_tegra_gpu_memory_manager` constructs an Ash-backed
`GpuMemoryBackend`, creates a generation-aware Tegra GPU VA region, and joins
them under `TegraGpuMemoryManager`. The manager owns each real
`VkBuffer`/`VkDeviceMemory` backing and the mapping metadata. Callers still
must integrate queue submission reservation/commit and fence completion with
the renderer. The helper does not imply that production NVN command submission
is complete.

## Validation

The Rust core unit suite covers persistent ELF memory across slices, typed
thread-query SVC output, terminal memory-fault propagation, per-thread stack
separation, rollback on invalid thread contexts, and MADD/MSUB behavior. CI
also builds the Rust core for Android ARM64 and verifies APK packaging.

A passing build and unit suite do not substitute for a physical Nothing Phone
3a test or a real homebrew NSO title boot. The device report from version
0.76.32 reported an NCA section `masterHashMismatch` and did not parse CNMT;
that must be resolved or reproduced using an independently verified package
before claiming the selected title content is executable.
