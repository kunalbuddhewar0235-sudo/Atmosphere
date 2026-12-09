# Phase 0.93H — Process-death interruption of a lifecycle audit

## Purpose

Prove that an Activity recreation is not confused with process death, and that a lifecycle audit checkpoint marked in progress is rejected after the Android application process is actually terminated and relaunched.

This phase complements, rather than replaces:
- Phase 0.93F — Activity background/foreground lifecycle and Vulkan recovery.
- Phase 0.93G — Activity-destruction latch negative control.
- Phase 0.91K — same-process framework Activity recreation.
- Phase 0.91L — user-controlled Force stop and cold relaunch after completed Vulkan sessions.
- Phase 0.91M — process termination while Vulkan submissions are in flight.

Phase 0.93H focuses on the lifecycle-audit checkpoint and its incomplete state.

## Test sequence

1. Tap **PHASE 0.93H · RUN ACTIVITY-RECREATION CONTROL**.
2. The app synchronously commits a checkpoint containing the current process-instance token and Activity-instance token, then calls `Activity.recreate()`.
3. The recreated Activity must observe the same process-instance token, a different Activity-instance token, and the same PID. The control checkpoint is committed as `CONTROL_PASSED`.
4. Tap **PHASE 0.93H · ARM PROCESS DEATH & TERMINATE**.
5. The app commits `AUDIT_IN_PROGRESS`, starts a background lifecycle-audit worker blocked on an unreleased `CountDownLatch`, and waits for proof that the worker has started and remains blocked.
6. The app synchronously commits `PROCESS_DEATH_KILL_REQUESTED`, including the worker-started / still-blocked evidence, then calls `android.os.Process.killProcess(android.os.Process.myPid())`.
7. After the app closes, manually relaunch Peanuts Atmosphere from its app icon. Do not clear storage or uninstall.
8. The new Activity reads the private SharedPreferences checkpoint. It must prove that the static process-instance token changed, that the Activity-instance token changed, and that the durable audit checkpoint still says `AUDIT_IN_PROGRESS` with no completion timestamp.
9. The app emits a report that marks the interrupted audit as rejected, then atomically stores the report and removes the checkpoint.

## Pass criteria

The Phase 0.93H report passes only when all of these are true:

- The Activity-recreation control passed: process identity remained unchanged while the Activity identity changed.
- The final kill-request checkpoint was committed and recovered after relaunch.
- The previous process-instance token differs from the new process-instance token. PID change is recorded as supporting evidence but is not the authoritative identity test.
- The previous Activity-instance token differs from the relaunched Activity-instance token.
- The checkpoint proves a background lifecycle-audit worker started and was still waiting on an unreleased latch at the kill point.
- The persisted audit state remains `AUDIT_IN_PROGRESS`; `auditCompleted` is false and no audit-completion timestamp exists.
- The report records `interruptedAuditWouldPass = false` and `guardRejectedInterruptedAudit = true`.

A process death before the final kill-request checkpoint, a same-process relaunch, a completed audit marker, a missing worker-started/unreleased-latch proof, or an invalid checkpoint must fail the phase.

## Device procedure and safety

Run only when no other lifecycle or Vulkan diagnostic is active. The app terminates its own process after the kill-request checkpoint is durable. This is an intentional diagnostic interruption; it is not an app crash. Relaunch the app manually and save the JSON report.

Do not clear app storage, uninstall the application, or reboot the device during the test. Those actions are outside this test's scope. If the app closes but you do not relaunch it, the report remains pending in app-private storage.

## Interpretation limits

- This verifies one controlled `killProcess()` termination and cold relaunch. It does not characterize Android low-memory-killer policy, timing, or recovery.
- It does not prove recovery after uninstall, Clear storage, app-data loss, or device reboot.
- The worker/latch is a controlled lifecycle-audit fixture. The test does not claim that arbitrary Phase 0.93F callbacks or an actual guest workload resume after process death.
- It is not a Vulkan, NVN, Horizon OS, or commercial Switch game-compatibility test.
- The test does not rely on `onDestroy()` being invoked during process termination. The process-token transition and recovered durable checkpoint are the proof.
