# Phase 0.98 — host RAM headroom diagnostics

The Android host profile now distinguishes the Java app heap class from physical system RAM. It reports total/available RAM, the low-memory threshold, and a conservative suggested resident guest-memory budget.

The policy reserves at least 512 MiB or Android's low-memory threshold (whichever is larger), then uses half of remaining headroom on ordinary devices and one quarter on low-RAM devices. The suggestion never exceeds the project's 4 GiB ceiling.

This is advisory telemetry, not a memory reservation or an allocator hard limit. Existing native guest GPU backing memory retains its independent 512 MiB cap. The current UI's prior “Memory class” display referred to the Java app heap class, not total device RAM.

Pure Kotlin regression tests cover reserve handling, low-RAM behavior, zero headroom, the ceiling and negative inputs.
