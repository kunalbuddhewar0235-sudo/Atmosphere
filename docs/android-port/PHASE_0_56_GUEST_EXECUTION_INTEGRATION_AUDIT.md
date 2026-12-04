# Phase 0.56 — Guest execution integration audit

## Decision

**Live guest-frame integration is blocked.** The Phase 0.55 lifecycle coordinator
is tested, but there is no live guest execution producer in the Android app
that can authoritatively emit guest frame, submission, and completion events.

This phase therefore records the verified integration boundary and the
requirements for the first safe integration. It deliberately does not connect
the coordinator to the synthetic Vulkan diagnostic path.

## Android app build boundary

The Android native target in `app/src/main/cpp/CMakeLists.txt` builds
`peanuts_vulkan` from the Vulkan probe/render/surface/resource sources and
the existing Maxwell/GPU-memory translation sources. It does not compile or
link `libraries/libmesosphere`, the Horizon kernel scheduler, an ARM64 guest
CPU execution core, Horizon SVC dispatch, or an NVN runtime.

The app manifest launches `.MainActivity`. The inspected activity invokes
native Vulkan diagnostic and surface benchmark entry points. No guest process
loader or guest execution loop is wired into this app target.

## Existing code and what it proves

### `GuestDrawRuntime`

The runtime allocates/maps one bounded guest GPU allocation, accepts writes,
processes a supported Maxwell B197 pushbuffer subset, snapshots validated
buffers, and resets its state. It has no frame scheduler, frame begin/end
events, queue submission API, or completion callback.

### `MaxwellGuestCommandProcessor`

The processor decodes a supported mapped pushbuffer, transactionally applies
supported Maxwell state, and emits validated draw candidates. Its own
contract explicitly excludes pushbuffer chaining, semaphore scheduling,
shader translation, and GPU submission. A successful decode is not proof
that a Vulkan command buffer was submitted.

### `vulkan_render.cpp`

The diagnostic renderer calls `buildGuestDrawFixture`, which constructs
synthetic vertex/index data and synthetic Maxwell method words in a temporary
`GuestDrawRuntime`. It then builds Vulkan resources and executes a diagnostic
indexed triangle, waits for a fence, and checks readback. This is a useful
end-to-end test of the currently supported data path, but it is not a game
submission. Its host submit-to-fence interval is not an isolated guest GPU
execution measurement.

### Atmosphère kernel scheduler source

The repository contains `libraries/libmesosphere` scheduler source, including
`KScheduler` and its priority-queue/thread-switch implementation. This is
the Horizon kernel scheduler implementation source, not an Android scheduler
API. It is not part of the `peanuts_vulkan` CMake target and cannot emit events
to the Android runtime merely because the source exists in the repository.

Compiling or calling isolated scheduler files would not create a functioning
guest OS. The scheduler depends on the wider Mesosphere kernel, architecture
context-switch/interrupt paths, kernel objects, memory management, and boot
sequence. A real integration requires a complete guest execution environment
and explicit boundaries between guest kernel scheduling and Android host
threads.

## Safe Phase 0.56 outcome

No runtime code was changed to fabricate a producer. The Phase 0.55
`GuestFrameLifecycle` remains an isolated, tested coordination primitive.

The following mappings are valid only after their corresponding producer
exists:

| Event | Required authoritative producer | Not an acceptable substitute |
|---|---|---|
| Begin guest frame | Guest title/runtime render lifecycle | Android surface callback |
| Guest profile | Guest NVN/render-target state or verified title profile | Surface dimensions or display refresh |
| Register command batch | Guest submission context | Arbitrary pushbuffer parser invocation |
| Submitted batch | Successful Vulkan queue submission associated with that guest context | Decoder success or command-buffer recording |
| Completed batch | Fence/timeline completion for that exact submission | CPU submit duration or unrelated fence wait |
| End guest frame | Guest render lifecycle boundary | Swapchain present unless one-to-one semantics are proven |
| GPU execution time | Supported Vulkan timestamp query around guest work, converted with timestamp period | Submit-to-fence wall-clock duration |

## Next implementation prerequisite

The next real execution milestone is not another telemetry wrapper. It is a
guest execution architecture decision and implementation plan covering:

1. Guest CPU execution/translation and process entry.
2. Horizon kernel/SVC and thread lifecycle, using Mesosphere as source evidence
   rather than assuming the kernel can be embedded as a standalone library.
3. Guest process memory and address-space ownership.
4. NVN/NVDRV or other verified graphics submission entry points.
5. A guest render lifecycle that can associate multiple command batches with
   one frame.
6. A Vulkan submission owner that associates queue submissions and completion
   primitives with those guest frame IDs.
7. A documented guest presentation profile independent of Android's 120 Hz
   display mode.

Only after these owners exist should Phase 0.55 be connected to the execution
path and guest telemetry. Until then, the existing Android triangle and
presentation benchmark remain host diagnostics.

## Acceptance criteria for a future integration PR

- Demonstrate an actual guest process/runtime path, not only synthetic fixture
  data.
- Trace the origin of guest frame begin/end and guest render profile values.
- Associate two or more command batches with one frame and distinguish the
  next guest frame.
- Mark submission only after successful Vulkan queue submission.
- Mark completion only from the corresponding fence/timeline result.
- Keep guest frame cadence and render extent independent of Android display
  refresh and swapchain extent.
- Report unsupported scheduler/NVN semantics explicitly; do not invent them.
- Add native tests for ordering, abort, in-flight completion, and stale IDs,
  plus device-side validation before claiming game execution.
