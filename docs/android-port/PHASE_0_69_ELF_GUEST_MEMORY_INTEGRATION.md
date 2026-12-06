# Phase 0.69: ELF memory integrated with guest process execution

## Scope

Phase 0.69 connects the existing static ELF loader and mapped guest memory to the existing synchronous GuestProcessExecutor. It validates memory permissions and contents through the process-owned address-space interface before executing the loaded entry point.

## Controlled fixture

A two-segment static ELF64/AArch64 ET_EXEC fixture is loaded:
- PT_LOAD #1: read/execute code at 0x10000 containing MOVZ X0,#42 followed by diagnostic SVC #0.
- PT_LOAD #2: read/write, non-executable data at 0x12000 with a four-byte file payload and a zero-filled BSS tail.
- The loader creates the separate read/write, non-executable guest stack.

## Integration checks

The host regression and Android device diagnostic verify:
- Two PT_LOAD segments plus the guest stack are owned by GuestProcessExecutor after loading.
- Code is fetchable but cannot be written.
- Data can be read/written but cannot be fetched as instructions.
- The BSS tail is zero-filled.
- The stack is readable/writable and non-executable.
- The loaded entry point executes through GuestProcessExecutor and reaches diagnostic SVC #0 with X0=42 and PC=entry+8.
- The process can be explicitly stopped and reset without retaining its address space or thread records.

## Interpretation and limitations

This is a controlled loader/runtime integration test, not a Nintendo Switch title loader. It does not implement Horizon process metadata, Horizon SVC/IPC, dynamic linking, PIE/ET_DYN, NRO/NSO, Horizon scheduler semantics, Tegra GPU virtual memory, or commercial game compatibility. SVC #0 remains a diagnostic boundary only.
