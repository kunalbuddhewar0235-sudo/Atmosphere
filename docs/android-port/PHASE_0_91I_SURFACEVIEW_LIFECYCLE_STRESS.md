# Phase 0.91I — Android SurfaceView destruction and recreation stress

## Purpose

Exercise the Android framework's real `SurfaceView` lifecycle by detaching an existing view, observing its actual `surfaceDestroyed` callback, attaching a distinct view, and observing a valid replacement surface before using it for Vulkan rendering.

This extends Phase 0.91H. Phase 0.91H destroyed and recreated `VkSurfaceKHR` while reusing one Android `ANativeWindow`. Phase 0.91I replaces the Android `SurfaceView` itself so Android must deliver a new holder/surface generation.

## Test sequence

The opt-in Phase 0.91I action performs three bounded cycles:

1. Capture the current `SurfaceView`, `SurfaceHolder`, `Surface`, and nonzero dimensions.
2. Start the real Android Vulkan triangle renderer for a short session on that surface.
3. Wait for the native call to return. The native renderer performs device-idle synchronization, retires its submissions, destroys its Vulkan objects, releases its `ANativeWindow` reference, and returns before the old view is detached.
4. Remove the exact old `SurfaceView` from the lifecycle test's container on the UI thread.
5. Wait for `surfaceDestroyed` from that exact old holder. The test does not synthesize or count a callback merely because `removeView` returned.
6. Create and attach a distinct `SurfaceView` on the UI thread.
7. Wait for `surfaceCreated` / `surfaceChanged` on the new holder and require a valid `Surface` with nonzero dimensions.
8. Repeat for all three generations, then run one final Vulkan session on the last replacement surface.

Each renderer session is sequential. The next Android view is not removed until the prior native renderer call has returned, and no new renderer session starts until the replacement surface is valid.

## Expected device report

A successful run must report:

- `cyclesCompleted = 3`.
- `surfaceDestroyed` callbacks observed for all three removed views.
- Three distinct replacement `SurfaceView` / holder generations attached and made valid.
- Four successful native Vulkan sessions: the initial generation, the first replacement, the second replacement, and the final replacement.
- A nonzero successful present-request count for each native renderer session.
- No timeout waiting for a framework lifecycle callback.
- No overlapping native renderer session.

The UI reports completed cycles, destruction callbacks, replacement surfaces, renderer sessions, and total successful present requests. Any failed renderer JSON, invalid surface, missing callback, cancellation, or timeout fails the phase and records the failing stage.

## Safety and cleanup boundaries

- The test is opt-in and bounded to three cycles.
- View mutations and callback observation occur on Android's UI thread.
- Vulkan rendering runs on a worker thread.
- Every renderer call returns and completes native teardown before its `SurfaceView` is removed.
- Stop/cancel and Activity pause request cancellation. Callback waits have finite timeouts.
- The test does not change the system display refresh rate and does not add 90/120 FPS targets.

## Limits

This test exercises real `SurfaceView` detach/reattach and replacement-surface callbacks inside the same Activity. It does not forcibly kill the process, recreate the Activity, inject Android `SURFACE_LOST` / `OUT_OF_DATE` errors, or simulate device loss. It is still a diagnostic triangle renderer, not a Switch game workload, NVN translation test, or proof of game compatibility.

Phase 0.91H and Phase 0.91I prove different lifecycle boundaries and must retain separate acceptance results.
