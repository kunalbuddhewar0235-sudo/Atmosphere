# Phase 0.54 — Guest frame lifecycle integration audit

## Outcome

**Integration is blocked by a missing guest execution lifecycle.** The current
repository has a bounded guest GPU memory / Maxwell command-ingestion path and
a synthetic Vulkan diagnostic draw, but it does not yet have an authoritative
guest scheduler, NVN render-target lifecycle, or guest presentation event.

Do not connect guest telemetry to the Android surface benchmark or infer a
guest frame from a pushbuffer batch. Doing so would mislabel host diagnostics
as game measurements.

## Audited execution paths

### Guest draw ingestion

`GuestDrawRuntime` owns a bounded mapped allocation, writes guest-provided
bytes, processes a supported Maxwell B197 pushbuffer subset, and snapshots
validated vertex/index buffers. Its public operations are initialization,
allocation writes, pushbuffer processing, snapshots, and reset.

A call to `processPushbuffer(guestGpuVa, wordCount, report)` is a command
batch boundary only. The implementation has no evidence that one batch equals
one guest frame. A frame may contain multiple command batches, and future
scheduling may submit work independently.

### Maxwell command processor

`MaxwellGuestCommandProcessor` decodes the currently supported mapped
pushbuffer subset and produces validated draw candidates. Its documented
non-goals include pushbuffer chaining, semaphore scheduling, shader
translation, and GPU submission. It therefore cannot define frame cadence.

### Vulkan diagnostic path

`vulkan_render.cpp` builds a synthetic guest draw fixture, creates Vulkan
resources, records an indexed diagnostic draw, submits it, waits on a fence,
and validates readback. The measured submit-to-fence duration is host-observed
wall time. It is not an isolated guest GPU execution timestamp.

### Android activity

`MainActivity` runs Vulkan surface/presentation diagnostics and automated
swapchain experiments. Its measured frame intervals and presentation timing
belong to the Android host surface loop. The app also displays the synthetic
guest-buffer integration result; it explicitly labels that fixture as
synthetic rather than live Switch execution.

### Telemetry and presentation contracts

`GuestFrameTelemetry` correctly requires explicit caller-supplied guest
profiles, frame boundaries, CPU-submit durations, and GPU execution durations.
`GuestPresentationProfile` separates guest render extent/cadence from host
swapchain extent and refresh rate. Neither contract currently has an
authoritative live-game producer.

## Required authoritative producer

Before telemetry can represent a game, the runtime needs a real execution
component that can establish all of the following from guest/runtime state:

1. A guest frame begins at a documented guest scheduling or render lifecycle
   boundary, not merely when a pushbuffer is parsed.
2. The active guest render-target extent and rational target cadence are
   supplied by the guest title/runtime contract. Android display refresh must
   not overwrite them.
3. All command batches belonging to that frame are associated with the same
   frame identifier, including supported submission dependencies.
4. CPU submission timing encloses guest command recording/submission work,
   excluding unrelated Android UI and host benchmark work.
5. GPU execution timing comes from Vulkan timestamp queries around the actual
   guest draw work, with valid queue-family timestamp support and timestamp
   period handling. Fence wait or submit-to-completion wall time is not a
   substitute.
6. Frame completion is signalled by an authoritative guest/runtime event.
   Swapchain present alone is not enough unless the runtime proves its
   one-to-one relationship with guest frame completion.
7. Missing, invalid, or unsupported timing remains missing; do not synthesize
   samples or silently fall back to host refresh measurements.

## Safe integration sequence

1. Implement or identify the guest execution/scheduling owner and document
   its event semantics from verified project evidence.
2. Add a monotonically increasing guest frame identifier and explicit
   begin/complete events at that owner.
3. Carry the active guest presentation profile with the frame context.
4. Associate supported Maxwell command batches and Vulkan submissions with
   that context without assuming one batch per frame.
5. Add GPU timestamp query scopes around the actual guest Vulkan work and
   convert ticks using the device timestamp period only when supported.
6. Publish completed frame samples to `GuestFrameTelemetry`; keep host
   surface diagnostics in their existing separate report.
7. Map only valid guest snapshots into `PerformanceGovernor`. Keep the
   governor advisory-only and keep DRS disabled unless the title explicitly
   supports it.

## Exit criteria

Phase 0.54 is not complete until a real producer exists and tests demonstrate
multiple command batches associated with one frame, distinct consecutive
frames, incomplete/aborted frames, invalid timestamps, absent GPU timestamps,
and correct guest-profile preservation under a 120 Hz Android host display.

Until then, the existing telemetry collector is a tested instrumentation
contract only. No live Switch-game frame telemetry or guest execution is
claimed.
