# Rust-native migration handoff

Updated: 2026-12-19

## Repository and branch
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Active branch: `rust/phase-2.33-rust-native-guest-core`
- Integration target: `android/accelerated-integration-staging`
- Never use `master`.
- Device target: Nothing Phone 3a (A059), Snapdragon 7s Gen 3 / Adreno 810, Android 17/API 37, arm64-v8a.
- Performance targets: native panel resolution, each title's native frame cadence, no upscaling/downscaling to manufacture performance, no frame generation and no forced 90/120 FPS. These are targets only until measured on device.
- Guest memory target remains a conservative 4 GiB logical and backing ceiling.

## User's non-negotiable architecture requirement
The project target is **100% Rust: no C++ implementation and no C++ compatibility adapters retained in the finished application**. Do not add C++ code, FFI bridges to new Rust modules, C++ loader wrappers, JNI C++ adapters, or more native implementation files. Replace existing native subsystems with Rust-owned implementations and remove the old implementation once its replacement is integrated and tested.

Important current truth: the repository still contains extensive legacy C++ and a Kotlin/Java Android shell in the older application. They have not yet been removed or replaced, and therefore the whole project is not yet 100% Rust. This branch adds a Rust-native guest runtime foundation; it deliberately does not claim to have completed the application conversion or produce the old APK.

## Rust-owned modules added on this branch
- `guest_memory.rs`: logical guest regions with lazy 4 KiB backing pages, separate logical and committed-memory counters, read/write/execute permissions, overlap/bounds checks, atomic preflight for cross-region writes, and conservative exclusive-store generations.
- `elf_loader.rs`: static ELF64/AArch64 ET_EXEC validation and loading directly into Rust `GuestMemory`. It checks header/table ranges, PT_LOAD flags, alignment, memory bounds, segment overlap, entry-point execution permission, stack collision, and memory budgets. File bytes are initialized at their exact guest offset; BSS and stack pages are not committed until written.
- `a64_cpu.rs`: a limited interpreter foundation with MOVZ, ADD immediate, LDR/STR X immediate, LDXR/STXR X64, CLREX, B, NOP, SVC and HLT. This is not a complete AArch64 implementation, not a JIT, and not yet a Switch-compatible CPU.
- `lib.rs`: registers the Rust-owned guest memory, ELF loader and interpreter modules.

## Important bugs found and corrected in this batch
1. Previous CI #1926 failed because the old Dynarmic C++ smoke target compiled the old ELF C++ adapter but did not link the new Rust ABI symbol. This was not a Rust unit-test failure.
2. The first Rust ELF planner had a segment vector type-inference compile error; corrected with an explicit vector type in the earlier branch, then superseded by a pure Rust loader.
3. The first AArch64 interpreter implementation converted a boolean directly into u64 for the STXR status register; replaced with explicit status 0/1.
4. The first A64 end-to-end test attempted STR to an unmapped guest address; added a test-only writable guest data mapping.
5. The initial guest-memory implementation allocated each mapping as one contiguous host vector, despite claiming sparse backing. Replaced with lazy 4 KiB pages and separate logical/committed accounting.
6. The first sparse-memory ELF loader still passed a full zero-filled PT_LOAD vector, eagerly committing BSS. Replaced with `map_with_data` so only file-backed pages are initialized.

## Validation pipeline on this branch
`.github/workflows/android-build.yml` is now a Rust-only validation workflow:
- Host `cargo test` for all Rust core modules.
- Host `cargo build` for the Rust static library.
- Android ARM64 `cargo ndk` static-library cross-build.
- Verify the ARM64 Rust artifact exists and is a valid archive.

The old C++/Dynarmic smoke target, C++ native regression suite, shader compilation and Gradle APK build are deliberately not called from this Rust-only validation workflow. The existing Android app is still legacy native code and is not validated or shipped by this branch. Do not represent this as a completed Android app build.

## Next full Rust replacement batches
1. Complete the Rust CPU core: add ARMv8-A integer/data-processing, branch/exception, load/store, SIMD/FP and system-register coverage, architecturally accurate exclusive-monitor granules, MMU/fault behavior, deterministic scheduler integration and instruction-level regressions.
2. Port PFS0/HFS0/XCI readers and package/NCA/CNMT/key/decryption pipeline into pure Rust, removing duplicate C++ package parsers rather than wrapping them.
3. Port NPDM authentication, process/thread state, SVC dispatch, IPC/HIPC/TIPC, handles, synchronization and Horizon HLE into Rust. Keep behavior source-verified.
4. Port Tegra GPU virtual memory, Maxwell command decoding, NVN state and graphics IR into Rust.
5. Implement the Vulkan renderer/orchestration in Rust and integrate Android Vulkan APIs without C++ shims.
6. Replace audio, controller/input, storage, lifecycle, telemetry and UI shell with Rust-owned code. Prefer an Android native activity Rust stack; no Kotlin/Java UI in the finished architecture.
7. Delete legacy C++ sources, JNI C++ entrypoints and CMake integration only after their Rust replacements are connected and the Rust-only application is buildable/tested.

## Safety and claims
- Use lawful homebrew fixtures and user-provided content/keys only.
- Do not distribute proprietary firmware, keys or commercial ROMs.
- A Cargo test or Rust static-library build does not demonstrate working commercial Switch games.
- Do not claim native-resolution/native-FPS gameplay, full compatibility, thermals or memory behavior without actual device evidence.
- For a new chat, first inspect this handoff, active PR/head commit and newest workflow run before editing.
