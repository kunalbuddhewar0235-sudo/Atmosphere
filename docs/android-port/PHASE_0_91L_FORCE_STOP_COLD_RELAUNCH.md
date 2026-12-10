# Phase 0.91L — Android Force-stop protocol and cold-process Vulkan recovery

## Purpose

Verify that the renderer can start cleanly in four distinct Android application process instances, with three user-operated Force stop and cold-relaunch transitions between sessions.

This phase is separate from Phase 0.91K (Activity recreation in one process), Phase 0.93H (controlled process termination during a lifecycle audit), and Phase 0.91M (self-termination while Vulkan submissions are in flight).

## Device procedure

1. Install the build containing Phase 0.91L report support and open Peanuts Atmosphere.
2. Wait until the SurfaceView is ready. Do not run another renderer or lifecycle diagnostic at the same time.
3. Tap **PHASE 0.91L · START PROCESS-DEATH RECOVERY TEST**.
4. Let session 1/4 finish and verify the UI says that native handles were retired.
5. Tap **ARM NEXT BACKGROUND PROCESS DEATH**.
6. Tap **OPEN APP INFO · FORCE STOP**. In Android App Info, tap **Force stop**.
7. Relaunch Peanuts Atmosphere from its launcher icon. Do not clear storage, uninstall, or reboot.
8. Wait for the next process to receive a new SurfaceView and complete its Vulkan session.
9. Repeat steps 5–8 after sessions 2/4 and 3/4. The fourth successful session completes the test.
10. Tap **SAVE PHASE 0.91L JSON** and provide the resulting file for analysis.

## Pass criteria

- Four completed Vulkan sessions across four unique process-instance tokens.
- Three process-death / cold-relaunch transitions, each checkpointed after the test's App Info handoff was opened.
- Each session has successful present requests, zero Vulkan errors, one VkInstance/VkDevice/ANativeWindow acquire-create and matching teardown, no active native handles after cleanup, and zero cleanup failures.
- The replacement process starts with zero native Vulkan/window counters and obtains fresh SurfaceView created/changed callbacks.
- The exported JSON records the process tokens, PIDs, per-session counters, transition count, app/device identity, failure stage if any, and timing.

## Evidence limitation

The application can record that it opened Android App Info through its test button and can prove that a fresh process instance appeared after relaunch. Android does not provide this app with a reliable callback proving that the user tapped the Force stop button. Therefore the operator must follow the prescribed procedure; the JSON explicitly records that the Force stop tap itself was not directly observed by the app.

## Scope limits

This test covers user-operated Force stop followed by cold relaunch. It does not characterize Android low-memory-killer policy, reboot behavior, app-data deletion, in-flight Vulkan submission loss, Switch guest execution, or commercial game compatibility.
