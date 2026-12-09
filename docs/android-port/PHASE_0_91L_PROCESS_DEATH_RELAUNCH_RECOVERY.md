# Phase 0.91L — Android process-death and cold-relaunch recovery

## Purpose

Validate that a durable application checkpoint survives a real Android process termination while the application is backgrounded, and that a fresh application process can reconstruct the test state, receive a new SurfaceView surface, and initialize a new Vulkan renderer session.

This extends the prior lifecycle phases:
- Phase 0.91H validates Vulkan swapchain and VkSurfaceKHR recreation while reusing the current Android native window.
- Phase 0.91I validates real SurfaceView detach/reattach within one Activity.
- Phase 0.91J validates Activity pause/stop/start/resume with renderer recovery in the same process.
- Phase 0.91K validates framework Activity recreation while the process remains alive.
- Phase 0.91L validates process termination and cold relaunch using a persistent checkpoint.

## User-controlled device procedure

The opt-in Phase 0.91L test performs four sequential one-second Vulkan renderer sessions across four process instances and three process-death/relaunch cycles.

For each process:

1. Confirm the current SurfaceView surface is valid.
2. Capture the process-local Vulkan instance/device and ANativeWindow counters as the baseline.
3. Run one short Vulkan presentation session.
4. Require successful present requests, zero Vulkan errors, exactly one instance/device/window acquisition-and-release cycle, zero active native handles, and zero new cleanup failures.
5. Persist the completed session record and process identity to app-private SharedPreferences using synchronous `commit()`.
6. For the first three processes, display an explicit instruction to arm the next process death.
7. The user taps the test's OPEN APP INFO button. This launches Android App Info and backgrounds Peanuts Atmosphere. The user presses Android's Force stop action there, then manually launches Peanuts Atmosphere again from its app icon.
8. The next process loads the durable checkpoint. It must have a different in-memory process-instance UUID token from the previous process, and must start with zero process-local native Vulkan/window counters.
9. Wait for the new process's real SurfaceView `surfaceCreated` and valid nonzero-size `surfaceChanged` callbacks.
10. Run the next Vulkan session on that new process's surface.

This is repeated until four successful renderer sessions and three verified process transitions have completed.

## Persistent checkpoint

The checkpoint is stored in app-private SharedPreferences. It contains:
- schema and active test stage;
- run ID;
- completed process-death/relaunch count;
- completed renderer-session count;
- accumulated successful present requests and Vulkan errors;
- the prior process PID and unique in-memory process token;
- the four-session record array.

The checkpoint is synchronously committed before the test sends the user to Android App Info. It is not stored only in an Activity Bundle or a static field. A process-local UUID is created when the application class is loaded; it changes when Android starts a new process even if the OS happens to reuse a PID.

The checkpoint is not expected to survive uninstall, Clear storage, or app-data deletion. Those actions are explicitly excluded from this phase.

## Fresh-process proof

After relaunch, before starting Vulkan rendering, the new process must observe:
- a process-instance token different from the prior token;
- the same run ID and prior completed session count;
- zero process-local VkInstance create/destroy/active counters;
- zero process-local VkDevice create/destroy/active counters;
- zero process-local ANativeWindow acquire/release/active counters;
- zero prior-process present requests, Vulkan errors, and cleanup failures;
- a new valid SurfaceView created/changed callback pair.

A PID change is recorded and displayed, but the process-instance UUID is the authoritative process identity check because operating systems may reuse numeric PIDs.

## Per-process renderer and native ownership checks

Each of the four process instances performs exactly one short Vulkan session. For every process session, the recorded deltas must be:
- one VkInstance created and one destroyed;
- one VkDevice created and one destroyed;
- one ANativeWindow reference acquired and one released;
- zero active instances, devices, and native-window references after renderer return;
- zero new cleanup failures;
- zero Vulkan errors;
- a positive successful present-request count;
- the native renderer idle after the session.

These native counters check top-level Vulkan and Android native-window ownership plus the resource-manager reset result. They are not a general-purpose native heap or Java-object leak detector.

## Acceptance criteria

A successful device run must show:
- 3/3 armed process-death and cold-relaunch transitions;
- 4/4 unique process-instance tokens;
- 4/4 successful sequential Vulkan renderer sessions;
- a valid new SurfaceView created/changed callback pair in every process;
- a positive aggregate successful present-request count;
- zero Vulkan errors;
- balanced VkInstance, VkDevice, and ANativeWindow deltas in all four processes;
- zero active native handles and zero new cleanup failures after every renderer session;
- no native renderer overlap and no SurfaceView readiness timeout.

Any unexpected process death before the durable termination checkpoint, unchanged process token, nonzero fresh-process native counters, missing SurfaceView callbacks, renderer failure, native-handle imbalance, cleanup failure, or cancellation fails the phase.

## What this test proves—and does not prove

The user-controlled Android Force stop action is used after the renderer has returned and released its native handles, with the Activity in the background. The app is then manually relaunched. This verifies durable checkpoint recovery across actual process termination, fresh-process identity, new SurfaceView acquisition, and Vulkan reinitialization.

This does not prove:
- Android low-memory-killer timing or policy;
- recovery while GPU/Vulkan work was still in flight;
- recovery after uninstall or Clear storage;
- automatic relaunch without user action;
- recovery after device reboot;
- commercial Switch game compatibility or NVN execution.

A force-stopped Android package does not automatically relaunch itself; the user must launch it explicitly. The display refresh mode is not changed, and no artificial 90/120 FPS target is introduced.
