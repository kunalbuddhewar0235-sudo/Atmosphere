# Phase 0.63B–0.63C: controlled static ELF64/AArch64 loader

## Scope

This phase adds a bounded loader for static ELF64, little-endian, AArch64, ET_EXEC test images and routes a controlled fixture through the production Android JNI entry point and existing Dynarmic GuestProcessExecutor.

It is a generic executable-loader milestone only. It is not a Nintendo Switch NRO/NSO loader, Horizon process loader, dynamic linker, or commercial game loader.

## Accepted image profile

- ELF magic, ELFCLASS64, ELFDATA2LSB, current ELF version.
- ET_EXEC, EM_AARCH64, standard 64-byte ELF header and 56-byte program headers.
- Bounded program-header count and image size.
- PT_LOAD segments only, with checked file/memory ranges, page alignment, non-overlapping page mappings and a bounded guest VA window.
- Read/write/execute permissions derived from p_flags; writable+executable mappings are rejected.
- BSS is zero-filled.
- Entry point must be 4-byte aligned and lie inside an executable load segment.
- A non-executable, read/write guest stack is mapped at a fixed diagnostic address.

## Explicitly rejected / unsupported

- PT_INTERP, PT_DYNAMIC, PT_TLS.
- Executable stack.
- ET_DYN/PIE, relocations, dynamic linking, TLS setup, auxv/libc startup, shared libraries.
- NRO, NSO, NCA, NSP, XCI and Horizon process metadata.
- Any claim of Horizon SVC, IPC, scheduling, or Switch compatibility.

## Validation

The host regression fixture is a tiny synthetic static ELF with two AArch64 instructions (MOVZ X0, #42; SVC #0). The test checks entry/stack setup, RX code mapping, zero-filled BSS, non-executable stack, and rejection of malformed headers, wrong machine, interpreter segment, invalid sizes, invalid entry and W+X permissions.

The production JNI diagnostic uses the same controlled ELF profile and executes through GuestProcessExecutor. SVC #0 is only the existing diagnostic exit boundary; it is not a Horizon SVC implementation.

A successful CI run proves compilation and host test execution. Device validation is still required before marking production ELF execution passed.