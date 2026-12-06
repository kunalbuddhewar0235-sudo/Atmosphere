# Phase 0.63E — controlled guest executor hardening

## Scope

This phase hardens the existing Dynarmic AArch64 host integration and
`GuestProcessExecutor` using deterministic synthetic instructions. It does not
add Horizon OS behavior, Switch SVC semantics, a scheduler, or commercial
executable support.

## Regression coverage

The host-native Dynarmic smoke target now checks:

- Guest memory fetch, load, and store permission faults at the CPU adapter.
- Fault propagation through `GuestProcessExecutor`, including the faulting
  address, callback and post-halt saved PCs independently constrained to the
  known faulting instruction window, register context, terminal thread/process
  state, and rejection of stop/rerun attempts after a fatal guest fault.
- Architectural state round-tripping for general registers, vector registers,
  PC, SP, PSTATE, FPCR, FPSR, TPIDR_EL0 and TPIDRRO_EL0.
- Multiple execution boundaries on the same guest thread. The second slice
  must restore the first slice's saved context and preserve prior register
  values.
- Repeated process create/run/stop/reset cycles using the same executor object,
  ensuring adapters are discarded before their session-owned address space.

## Exit semantics

The fixture's `SVC #0` is only a diagnostic execution boundary. It is reported
as `SupervisorCall`; it is not treated as a clean Horizon process exit. The
host explicitly requests process shutdown after the fixture's final boundary.
Fatal memory faults remain terminal and cannot be converted into a successful
stop.

## Evidence boundary

A passing host-native regression suite validates the controlled adapter and
executor contracts on the CI host. It does not prove Android-device fault
handling, real Switch process loading, Horizon scheduling/SVCs, NVN translation,
or game compatibility. Device-side fault injection remains a separate gate.
