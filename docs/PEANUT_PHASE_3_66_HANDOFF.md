# Peanut Atmosphere — Phase 3.66 handoff

Updated: 2026-12-23

## Branch and base

- Target: android/accelerated-integration-staging at 52762de83caad15017571e2668b4a3555f89bb3b.
- Feature branch: rust/phase-3.66-ufs22-read-path-regressions.
- Scope: UFS-backed package read-path audit and host regressions. Phase 3.65 is already merged via PR #394.

## Changes in this phase

- Add ReadAt::read_exact_at forwarding to PFS0, HFS0, XCI content/range, plain NCA section, encrypted NCA-CTR section and CNMT-hash-matched NCA views.
- Remove redundant wrapper identity checks where the backing source performs the authoritative before/after positional-read check.
- Keep bounds validation and zeroization of failed encrypted/plain NCA section read buffers.
- Add an explicit default NCA hash method consuming the 1 MiB bounded sequential chunk constant.
- Add deterministic host tests for Maxwell context bounds/state and for PFS0 nested-check count plus 1 MiB chunk behavior.
- No data is cached without a content/identity contract; no ROM, keys or firmware are modified.

## UFS 2.2 note

The 1 MiB scratch chunk is bounded and is only a conservative default to amortize read overhead. It is not a benchmark result. The physical A059 must be measured for throughput, load time, memory pressure and sustained thermal behavior before making device-performance claims. The 4 GiB guest-memory ceiling is unchanged.

## Remaining integration blockers

- Maxwell launch snapshots are process-owned but there is still no real NVN command-stream decoder feeding them.
- The current GPU path remains a diagnostic SM53 FADD/FADD32I subset, not a game renderer.
- NativeActivity does not yet own an authenticated title session and production frame loop.
- Physical A059 device verification remains outstanding.

## Next phase

Connect decoded Maxwell/NVN launch state to a title-session-owned renderer, with read/write resource coherence, asynchronous Vulkan submission/fence retirement, and bounded storage-to-memory streaming.
