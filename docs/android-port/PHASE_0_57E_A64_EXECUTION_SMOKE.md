# Phase 0.57E — real Dynarmic A64 execution smoke test

## Goal

Execute controlled AArch64 guest instructions through the pinned Dynarmic JIT and the same adapter/address-space implementation intended for the Android runtime. Unlike the earlier compile-only gate, this phase runs the JIT on the CI host and checks architectural effects and fault behavior.

## Test coverage

- Execute MOVZ, STR, ADD and SVC instructions from guest memory.
- Verify the SVC exit record and architectural PC/register state.
- Verify guest memory is changed by the guest STR instruction.
- Save and restore A64 thread state through the adapter.
- Modify executable bytes, explicitly invalidate the Dynarmic code-cache range, rerun, and verify the changed instruction takes effect.
- Reject instruction fetch from a non-executable mapping.
- Report unmapped guest LDR and STR accesses as memory faults with the faulting guest address.

The test uses a tiny synthetic instruction sequence, not Nintendo Switch code or Horizon services.

## Build and execution

- A separate host CMake project fetches the same immutable Dynarmic commit used by the Android build.
- It builds the same `dynarmic_a64_adapter.cpp` and `mapped_guest_address_space.cpp` sources and runs the smoke executable with CTest.
- Both Android CI workflows run this host execution test, in addition to the existing host regression suite and Android ARM64 APK build.

## Scope limits

- A successful host JIT smoke test proves the adapter can execute this controlled A64 subset on the CI host. It does not prove Android ARM64 runtime behavior on the Nothing Phone 3a.
- It does not implement exclusive/atomic instructions, Horizon SVC services, process loading, scheduling, exception delivery, shared memory, or Switch GPU submission.
- The guest memory mapping abstraction remains byte-granular host backing storage, not a Horizon page-table implementation.
- No game compatibility, native game frame rate, or performance claim is made.

## Next gate

Run the smoke test on an Android ARM64 device or emulator through a dedicated native test entry point. Then add the missing exclusive monitor and process/thread lifecycle components before loading guest binaries.
