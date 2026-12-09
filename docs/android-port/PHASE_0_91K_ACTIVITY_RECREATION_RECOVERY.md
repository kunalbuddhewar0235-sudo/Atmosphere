# Phase 0.91K — Framework Activity recreation and Vulkan recovery

## Purpose

Validate a real Android framework Activity recreation while the application process remains alive. The test calls `Activity.recreate()` three times, restores an in-process checkpoint in each new Activity instance, waits for a new SurfaceView surface, then executes another Vulkan presentation session.

This extends Phase 0.91J:
- Phase 0.91J tests user-driven Home/background/foreground transitions on one Activity instance.
- Phase 0.91K tests old Activity destruction and new Activity creation inside the same process, including recreation-state restoration and Vulkan reinitialization.
- Phase 0.91L will separately cover process death and relaunch.

## Important manifest constraint

The current manifest declares `orientation|screenSize|keyboardHidden` in `android:configChanges`, and the app is locked to landscape. Those declared configuration changes are handled by the Activity; Phase 0.91K therefore does not claim that an orientation or screen-size configuration change automatically caused recreation.

Instead, Phase 0.91K uses Android's explicit `Activity.recreate()` API. This requests a real framework Activity replacement and proves the lifecycle/state-restoration boundary, but is not a test of a user/system-triggered configuration change.

## Test sequence

The opt-in control performs four sequential native Vulkan sessions across one initial Activity and three recreated Activity instances:

1. Capture the process ID and baseline process-wide Vulkan/native-window counters.
2. Run one short Vulkan presentation session on the initial Activity's valid SurfaceView.
3. Save a bounded test checkpoint in `onSaveInstanceState` and a process-local static checkpoint. The checkpoint contains the original PID, recreation request count, lifecycle callback counts, renderer session count, present totals, and baseline native handle counters.
4. Request `Activity.recreate()`.
5. The old Activity must observe `onPause`, `onStop`, and `onDestroy`.
6. The new Activity must receive the checkpoint in the same PID, increment the confirmed recreation count, and observe `onStart` and `onResume`.
7. Wait for the new Activity's SurfaceView to deliver `surfaceCreated` and a valid nonzero-size `surfaceChanged` callback.
8. Start a fresh Vulkan renderer session on the replacement surface.
9. Repeat steps 3–8 until three completed recreations and four completed Vulkan sessions have occurred.

The test will not render against the old Activity's surface after recreation, and it will not start a new native renderer session until the new SurfaceView surface is valid.

## Same-process and state-restoration checks

The checkpoint records the original Linux process ID. Each restored Activity must observe the same PID. If saved state is restored in a different process, the test reports a process change and does not count it as an Activity recreation pass; process-death recovery belongs to Phase 0.91L.

The process-local static checkpoint complements the Bundle checkpoint across Activity instances. It is not persistent storage and is expected to disappear when the application process dies.

## Native lifetime checks

The final report compares process-wide native counters against the baseline captured before the first renderer session. For four sequential sessions, the expected deltas are:

- 4 Vulkan instances created and 4 destroyed.
- 4 Vulkan devices created and 4 destroyed.
- 4 ANativeWindow references acquired and 4 released.
- Zero active Vulkan instances, devices, or native-window references after the final session.
- Zero new device-idle or resource-manager cleanup failures.
- Zero Vulkan errors and a positive count of successful present requests.
- The native renderer must be idle at the final check.

These counters provide a bounded check of top-level Vulkan and Android native-window ownership plus the resource-manager reset result. They are not a general-purpose heap, Java object, or native allocator leak detector.

## Acceptance criteria

A successful device run must show:

- 3/3 explicit framework Activity recreations in the same process.
- At least 3 observed `onPause`, `onStop`, and `onDestroy` callbacks from the old Activity instances.
- At least 3 observed `onStart` and `onResume` callbacks in restored Activity instances.
- At least 3 new SurfaceView `surfaceCreated` and valid `surfaceChanged` callbacks.
- 4/4 successful sequential Vulkan renderer sessions.
- Positive successful present-request count and zero Vulkan errors.
- Balanced Vulkan instance, Vulkan device, and ANativeWindow create/destroy or acquire/release deltas.
- Zero active native handles and zero new cleanup failures after the final session.
- No surface readiness timeout and no renderer overlap.

Any process-ID change, unexpected Activity recreation, callback timeout, renderer failure, cancellation, unbalanced handle count, or cleanup failure fails the phase.

## Safety and limits

- The test is opt-in and bounded to three Activity recreations.
- Each renderer session lasts one second.
- The app remains in the same process; no force-stop, process kill, or app-data clearing is performed.
- A background transition during an active renderer session or while waiting for the replacement surface fails the test rather than being counted as a planned recreation.
- Severe thermal status cancels the test.
- The Android display refresh mode is not changed; no artificial 90/120 FPS target is added.
- The test does not demonstrate automatic recreation caused by orientation/screenSize because those are handled by the current manifest.
- Process-death, OS kill, relaunch, persistent checkpoint recovery, and restart after low-memory termination remain outside Phase 0.91K and require Phase 0.91L.
- This is a lifecycle/triangle-render diagnostic, not a Nintendo Switch game workload, NVN translation test, or evidence of commercial game compatibility.
