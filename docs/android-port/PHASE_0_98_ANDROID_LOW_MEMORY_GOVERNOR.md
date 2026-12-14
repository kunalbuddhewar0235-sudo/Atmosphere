# Phase 0.98 — Android low-memory signal in host diagnostics and governor

## Finding

The Android governor used the available-memory fraction but ignored ActivityManager.MemoryInfo.lowMemory. Android can explicitly signal low-memory pressure even when a single total-RAM fraction appears healthy. The startup host profile also displayed the app heap class without total/available system RAM, making those separate limits easy to confuse.

## Correction

- AndroidHostProfile now captures total RAM, available RAM, Android's low-memory threshold, and ActivityManager's lowMemory flag.
- Startup diagnostics label memoryClass as the app heap class and show system RAM separately.
- PerformanceGovernor accepts the explicit lowMemory signal and recommends reducing nonessential work before cadence/bottleneck decisions.
- The Vulkan stress summary passes the live lowMemory flag to the governor.
- A unit test verifies that an explicit low-memory signal takes priority even when the available fraction is otherwise healthy.

## Device impact

This adds a small MemoryInfo sample at startup and uses the existing sample already collected for the benchmark summary. It does not allocate guest memory, modify clocks, change display refresh, force guest FPS, or alter guest resolution. The governor remains advisory; this phase does not claim to dynamically cap a commercial game's guest allocation.

## Scope

The app heap class is not the total Android RAM limit, and neither number alone guarantees that a 4 GiB guest address space can be physically backed. Guest CPU backing remains lazy and bounded by the existing address-space budget. No Switch title loading or game compatibility is added.
