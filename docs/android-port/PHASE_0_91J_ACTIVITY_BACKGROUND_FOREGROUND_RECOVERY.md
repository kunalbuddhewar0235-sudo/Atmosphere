# Phase 0.91J — Android Activity background/foreground and Vulkan recovery

## Purpose

Validate the app's real Activity lifecycle transitions when the user sends Peanuts Atmosphere to the background with Home and later returns to it. After each return, run a new Android Vulkan presentation session against the currently valid SurfaceView surface.

This is separate from Phase 0.91I:
- Phase 0.91I explicitly detaches and replaces the SurfaceView while the Activity remains active.
- Phase 0.91J observes Android's actual Activity pause/stop/start/resume callbacks and whether Android retains or destroys/recreates the Surface while the Activity is backgrounded.

## Device procedure

The opt-in Phase 0.91J control performs three user-assisted Home/return cycles:

1. Capture baseline process-wide Vulkan lifetime counters.
2. Run one short foreground Vulkan session and require successful present requests and zero Vulkan errors.
3. Show a prompt instructing the user to press Home, wait until the launcher is visible, and reopen Peanuts Atmosphere.
4. Wait for the actual Activity `onPause` and `onStop` callbacks.
5. After the app returns, wait for actual `onStart` and `onResume` callbacks.
6. Observe whether Android delivered `surfaceDestroyed` while backgrounded. If the current SurfaceView surface was destroyed, wait for a valid replacement `surfaceCreated` surface. If Android retained the surface, confirm the retained surface is still valid.
7. Run a fresh Vulkan renderer session on the foreground surface and require nonzero successful present requests and zero Vulkan errors.
8. Repeat the Home/return procedure three times.

The test performs four sequential native Vulkan sessions in total: one initial foreground session and one after each of the three foreground returns. It never tries to use a Surface while the Activity is backgrounded.

## Native lifetime and cleanup checks

The native surface diagnostics expose process-wide counters for:
- VkInstance objects created, destroyed, and currently active;
- VkDevice objects created, destroyed, and currently active;
- ANativeWindow references acquired, released, and currently active;
- cleanup failures from the cleanup-time device-idle check or device-resource-manager reset.

For a passing run, the counter deltas across the four renderer sessions must be:
- 4 Vulkan instances created and 4 destroyed;
- 4 Vulkan devices created and 4 destroyed;
- 4 ANativeWindow references acquired and 4 released;
- zero active instances, devices, or native-window references after the final session;
- zero new cleanup failures.

Each session must produce at least one successful `vkQueuePresentKHR` request and report zero Vulkan errors. These process-wide counters are a bounded diagnostic of top-level handle ownership and resource-manager reset; they are not a general-purpose native heap/leak detector.

## Acceptance criteria

A successful device run must show:
- 3/3 completed Home/background/foreground cycles;
- at least 3 observed `onPause`, `onStop`, `onStart`, and `onResume` callbacks;
- 4/4 successful sequential Vulkan renderer sessions;
- a positive total successful present-request count;
- zero Vulkan errors;
- balanced Vulkan instance, Vulkan device, and ANativeWindow create/release deltas;
- zero active native parent handles after all sessions;
- zero new native cleanup failures;
- no timeout waiting for Activity or surface readiness callbacks.

The UI separately reports how many real `surfaceDestroyed` callbacks occurred while backgrounded, how many surface generations were recreated after return, and how many were retained. Android is allowed to keep a SurfaceView surface alive across a particular background transition; the test records observed platform behavior rather than fabricating a destruction event.

## Safety and limits

- The test is opt-in, bounded to three user-assisted cycles, and each Vulkan session lasts one second.
- Do not force-stop the app or swipe it away from Recents during this test.
- Stop/cancel releases the test's callback waits.
- Thermal severe status cancels the test.
- The display refresh rate is not changed; no artificial 90/120 FPS target is introduced.
- If the process is killed while backgrounded, the in-memory worker and counters are lost. That is a separate process-death scenario and is not counted as a Phase 0.91J pass.
- Activity recreation due to configuration change and explicit process-death/relaunch recovery require separate tests.
- This remains a diagnostic triangle renderer, not a Nintendo Switch game workload, an NVN translation test, or evidence of commercial game compatibility.
