# Phase 0.66: static ELF loader robustness

## Scope

Phase 0.66 hardens the existing bounded static ELF64/AArch64 ET_EXEC loader through adversarial host regression tests. It does not expand the accepted executable format and does not implement Horizon process loading.

## Loader invariants exercised

- Failure clears the output result, returns a diagnostic, and leaves the destination address space unmapped.
- Successful loading maps each PT_LOAD segment with its declared R/W/X permissions, zero-fills BSS, and creates a separate non-executable read/write stack.
- An already populated address space is rejected without changing its mappings.
- Multiple non-overlapping PT_LOAD segments load independently; a read/write segment remains non-executable.
- ELF identity, class, endianness, version, type, machine, header sizes, program-header count/table bounds and arithmetic overflow are checked.
- PT_INTERP, PT_DYNAMIC, PT_TLS, unsupported/no-load segment layouts, executable PT_GNU_STACK, malformed segment sizes, file bounds, virtual-address bounds, alignment, page overlap, invalid entry points, W+X and unknown permission flags are rejected.
- A memory budget too small for the image plus stack and an image larger than 32 MiB are rejected before guest mappings are retained.

## Lifecycle coverage

The existing Dynarmic A64 host smoke suite continues to exercise repeated execution slices, repeated create/run/stop/reset cycles, and terminal fault handling through GuestProcessExecutor. Phase 0.66 adds loader-focused regression coverage; these host tests do not constitute Android device fault injection.

## Verification

The unified Android workflow compiles and runs `static_elf64_aarch64_loader_test.cpp` with warnings treated as errors, runs the existing Dynarmic host execution suite, runs the full native regression suite, and builds/verifies both Android ARM64 APKs.

A green workflow proves the host-side regression suite and APK build. It does not prove every malformed-input case on the phone, Horizon ABI support, dynamic ELF/PIE, NRO/NSO, or commercial Switch game compatibility.
