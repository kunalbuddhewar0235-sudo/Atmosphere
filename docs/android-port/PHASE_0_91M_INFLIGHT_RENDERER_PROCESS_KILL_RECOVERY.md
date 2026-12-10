# Phase 0.91M — In-flight Vulkan process-kill and cold recovery

**Evidence build:** `0.76.13-phase0.91m-inflight-report` (version code 90). **Export:** `peanuts-atmosphere-inflight-vulkan-process-kill-v1.json`.

## Purpose

Validate that Peanuts Atmosphere can be started again in a fresh Android process after the application process is explicitly terminated while the Vulkan renderer is active and a frame fence has recently been observed as unsignalled. The new process must reconstruct the durable test checkpoint, verify Android's historical exit record for the old PID reports `REASON_SIGNALED` with signal status `SIGKILL`, obtain a new SurfaceView surface, and complete a new Vulkan presentation session. A durable pass/fail JSON report is committed to app-private storage and can be exported from the Phase 0.91M section.

This is a separate boundary from Phase 0.91L:
- Phase 0.91L performs an Android App Info Force stop after the renderer has already returned and released native handles.
- Phase 0.91M starts the renderer, observes successful queue-present requests and a recently sampled unsignalled Vulkan frame fence, commits that evidence, then explicitly kills its own process with `android.os.Process.killProcess()`.
- Recovery is performed only after the user manually launches the app again.

## Instrumentation

The Android surface renderer exposes two additional values through `surfaceStats()`:
- `pendingGpuSubmissions`: count of frame submissions whose `VkFence` was most recently queried and returned `VK_NOT_READY`.
- `pendingGpuFenceSampleAgeMs`: age of the most recent fence-status sample based on a monotonic clock; `-1` means no sample has yet been recorded in the current process.

A submission is marked pending immediately after `vkQueueSubmit` accepts it. After each successful present, the render loop queries the outstanding frame fences with `vkGetFenceStatus`. A signalled fence is no longer counted as pending. The counter is also retired when the corresponding frame fence wait succeeds, or reset after a successful `vkDeviceWaitIdle` during orderly renderer shutdown.

The Phase 0.91M monitor requires:
- the renderer is still marked running;
- at least two successful `vkQueuePresentKHR` requests have been recorded;
- one or more frame fences were recently sampled as `VK_NOT_READY`;
- the fence sample age is no more than 50 ms;
- the same evidence remains valid after the persistent checkpoint has been synchronously committed.

The monitor commits a versioned checkpoint containing the run ID, start time, previous PID, unique process token, successful present count, pending-fence count, most recent fence-sample age, checkpoint timestamp, renderer-running state, and explicit kill mechanism to app-private SharedPreferences before calling `killProcess()`. The fresh process queries `ActivityManager.getHistoricalProcessExitReasons(packageName, oldPid, 10)` and requires the matching record to report `ApplicationExitInfo.REASON_SIGNALED` and `OsConstants.SIGKILL`.

## User procedure

1. Install the Phase 0.91M APK and launch Peanuts Atmosphere.
2. Keep the app in the foreground with the SurfaceView visible.
3. Scroll to **PHASE 0.91M · IN-FLIGHT VULKAN PROCESS-KILL / COLD-RECOVERY**.
4. Tap **RUN IN-FLIGHT PROCESS-KILL TEST**.
5. The app starts a bounded 30-second Vulkan presentation session and waits for recent unsignalled frame-fence evidence. Do not press Home or background the app.
6. When the evidence and durable checkpoint are committed, the app terminates its own process. The screen will disappear.
7. Manually launch Peanuts Atmosphere again from its app icon.
8. The new process validates its process token and clean native counters, waits for the new SurfaceView callbacks, and automatically runs a two-second Vulkan recovery session.
9. Wait for the recovery renderer to finish. The final status must show PASS and Android's exit history must confirm SIGKILL.
10. Tap **SAVE PHASE 0.91M JSON**, save `peanuts-atmosphere-inflight-vulkan-process-kill-v1.json`, and upload it for validation. Failure and interrupted-checkpoint paths also produce a durable JSON report where persistence succeeds.

Do not clear app storage or uninstall between termination and relaunch.

## Acceptance criteria

A passing device run requires:
- a persistent checkpoint in the `IN_FLIGHT_RENDERER_OBSERVED` stage;
- a previous-process PID and unique process token, with a different process token after relaunch;
- Android historical exit information for the previous PID reporting `REASON_SIGNALED` and signal status `SIGKILL`;
- a versioned checkpoint whose persisted fence sample age was no more than 50 ms at checkpoint creation;
- at least two successful present requests before termination;
- at least one frame fence sampled as `VK_NOT_READY` with sample age at most 50 ms at the final pre-kill check;
- a successful synchronous checkpoint commit before explicit process termination;
- a fresh process with zero Vulkan instance/device/native-window active handles, zero lifetime counters, zero pending submissions, and no running renderer;
- new valid SurfaceView `surfaceCreated` and nonzero-size `surfaceChanged` callbacks;
- a successful post-relaunch Vulkan recovery session with a positive present count and zero Vulkan errors;
- one balanced VkInstance create/destroy pair, one VkDevice create/destroy pair, one ANativeWindow acquire/release pair, zero active handles, zero pending submissions, and zero cleanup failures after recovery.

A checkpoint left at `ARMED` or an unexpected recovery stage is reported as failure, not pass. A renderer that completes before fresh pending-fence evidence is obtained also fails the phase.

## What this phase proves — and does not prove

A successful run proves the app's explicit `killProcess()` path was followed by a fresh process, and Android's exit history independently reports SIGKILL for the previous PID. It also proves a recent observation of an unsignalled Vulkan frame fence and successful present requests, followed by fresh-process SurfaceView and Vulkan recovery. The exit record confirms the signal type and number, but cannot by itself identify which component sent the signal.

It does **not** prove:
- Android low-memory-killer or system-selected process-kill policy;
- that the GPU was still executing instructions at the exact instant of SIGKILL; a fence observed as `VK_NOT_READY` can signal immediately afterward, so the bounded evidence is recent but not an atomic cross-device snapshot;
- that Android's exit-history entry identifies the sender of SIGKILL; it only records the exit reason and signal number;
- physical display scanout of the submitted frames; present-request counters record successful `vkQueuePresentKHR` requests, not confirmed displayed frames;
- recovery of a real Switch game, NVN execution, shader translation, Horizon services, app-data deletion, reboot, or automatic relaunch.

No forced refresh-rate target is introduced. The renderer uses the device's current display mode and existing present-mode settings.
