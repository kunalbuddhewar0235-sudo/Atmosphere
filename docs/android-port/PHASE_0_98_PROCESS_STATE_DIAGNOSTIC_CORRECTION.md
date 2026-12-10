# Phase 0.98 — Process-state diagnostic correction

## Observed device failure

The Phase 0.73 process-state robustness diagnostic reported:

`terminal-fault-recovery · Running process did not enter Stopping · 0/64 cycles · 34/36 checks`

The first failing assertion was in the independent-process lifecycle segment, before the terminal-fault checks. The diagnostic continues collecting checks after a failure. Before this correction, it also advanced its mutable stage label, so the later report misleadingly named `terminal-fault-recovery` even though the first failure was in the preceding process-stop scenario. The corrected probe preserves the stage associated with the first failed check and reports that stage alongside the first failure detail.

## Root cause

The probe performed this sequence:

1. Start thread 1.
2. Block thread 1, releasing execution ownership.
3. Resume thread 1.
4. Immediately request process stop and expect `Stopping`.

The lifecycle contract changed in Phase 0.95: `resumeThread()` moves `Blocked → Ready`; it does not assign execution ownership. Only `startThread()` changes `Ready → Running`. Therefore, the process was correctly in `Ready` when `requestStop()` was called. A stop from `Ready` completes immediately as `Stopped`, so the next attempted save of a running-thread exit was also invalid.

This was a stale assumption in the Android JNI diagnostic, not a defect in the lifecycle implementation.

## Correction

- The JNI probe now checks that resume leaves the process and thread in `Ready`.
- It explicitly selects the resumed thread with `startThread()` and verifies the process becomes `Running` before requesting stop.
- It verifies that stop enters `Stopping`, retains the active execution owner, and cancels the other ready thread.
- It preserves the stage of the first failed check instead of reporting whichever section happened to be running when diagnostic collection ended.
- The host session test adds a complementary case proving that stopping a resumed-but-not-yet-selected thread completes immediately and prevents later execution.
- The Android app version is `0.76.18-phase0.73-state-probe-fix`, version code 95.

## Validation boundary

The unified CI pipeline must pass the full host C++ regression suite, Android unit tests and lint, ARM64 APK build and verification, and isolated CPU smoke APK build. After installation, rerun the Phase 0.73 process-state diagnostic on the device. A green CI run alone does not prove the device diagnostic passes.

No guest scheduler, parallel guest execution, Horizon synchronization ABI, or commercial Switch workload is added by this correction.
