# Phase 1.35 — NPDM process core and thread-priority profile

## Source-backed format

Atmosphère's NPDM definitions are in
`libraries/libstratosphere/include/stratosphere/ldr/ldr_types.hpp`.
The 0x80-byte META header provides `default_cpu_id` at 0x0F, the main thread
priority at 0x0E, and absolute ACI0/ACID offsets and sizes at 0x70–0x7F.
ACI0 and ACID each contain a relative Kernel Access Control (KAC) offset and
size.

Atmosphère's `ldr_capabilities.cpp` identifies the KernelFlags capability
with the low three tag bits set (0b111). Its 32-bit layout contains the
maximum/lowest thread priority, minimum/highest thread priority, minimum
virtual core ID, and maximum virtual core ID. The loader validates ACI0
capabilities against ACID restrictions.

Mesosphere's `kern_k_capabilities.cpp` derives the process core mask from
the inclusive minimum-to-maximum core range. It also rejects user priority
ranges that include the kernel-only priorities below 4. `StartProcess` then
checks the NPDM default CPU ID against that process mask.

## Bugs found and corrected

Phase 1.34 corrected the -2 process-ideal-core sentinel and enforced a process
core mask, but the CreateThread SVC still accepted any globally valid priority
(0–63). Atmosphère checks the requested priority against the process priority
mask. A child thread could therefore be accepted by this runtime when the
same request would be rejected by the source kernel.

The production executor now accepts a validated `GuestNpdmThreadAffinity`
profile and retains:
- the contiguous virtual-core mask and NPDM default CPU ID;
- the process minimum and maximum user-thread priorities; and
- the NPDM main-thread priority used to initialize the process's initial
  thread record.

The initial thread receives NPDM's main-thread priority and default CPU.
The CreateThread SVC validates the requested core and priority against both
the global ABI and configured process policies before child allocation. The
executor repeats both checks at its own public creation boundary, so direct
internal callers cannot bypass the process mask or priority interval. The
process-ideal-core sentinel resolves to NPDM's default CPU ID; explicit cores
outside the process mask are rejected.

## Parser safeguards

`parseGuestNpdmThreadAffinity` is a bounded structural extractor:
- maximum input size is 0x8000 bytes, matching Atmosphère's metadata cache;
- validates META, ACI0 and ACID magic and section extents;
- rejects overlapping ACI0/ACID sections and malformed/unaligned KAC extents;
- requires exactly one KernelFlags capability in each KAC;
- validates the ACI0 core/priority ranges against ACID restrictions;
- validates default_cpu_id and main_thread_priority against the derived ranges;
- resets the output profile on every failure.

The parser does **not** verify the ACID RSA-PSS signature, program ID range,
file-access controls, service-access controls, or other KAC capabilities. It
must not be treated as an authentication or complete NPDM validator. The
profile application API is intended to be called only after the trusted
metadata-loading path has authenticated and validated the NPDM.

## Validation

The regression suite includes positive and negative NPDM fixtures, including
truncated/bad headers, bad section bounds, overlap, malformed KAC ranges,
missing/duplicate KernelFlags, invalid core/priority ranges, ACID restriction
violations, and out-of-range default CPU/main priority. The production
Dynarmic smoke test additionally exercises parser-to-executor profile
application, SVC core resolution, priority boundaries and configuration
lifecycle restrictions.

## Device and integration boundaries

- The guest core namespace remains the four Switch virtual cores. No direct
  mapping to Android CPU IDs or CPU-affinity pinning is introduced.
- Existing generic arm64-v8a build settings, lazy guest-memory backing and
  logical 4 GiB mapping ceiling are unchanged.
- No FPS override, guest resolution change or performance gain is claimed.
- The current static ELF64/AArch64 diagnostic loader does not load NPDM.
  The profile parser and executor integration are ready for a future trusted
  NPDM-aware launch path; no live commercial-game loader is claimed.
