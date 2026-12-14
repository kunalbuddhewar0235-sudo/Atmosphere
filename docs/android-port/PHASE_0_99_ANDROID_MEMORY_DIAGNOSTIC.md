# Phase 0.99 — distinguish Android app heap from physical RAM

## Issue

The host diagnostic displayed ActivityManager.memoryClass as a generic "Memory class". That value describes the app's managed Java heap class; it is not total physical RAM and does not describe native C++ memory capacity. This was ambiguous on devices where the shown 256 MiB Java heap class is much smaller than installed physical RAM.

## Change

The diagnostic now reports separate fields:
- normal and large per-app Java heap classes;
- total physical device RAM from ActivityManager.MemoryInfo.totalMem;
- currently available system RAM from MemoryInfo.availMem;
- Android low-memory and low-RAM indicators.

The available-memory value is a startup snapshot, not a reservation or guarantee. Native guest-memory allocation must still enforce its own bounded budget and handle allocation failures.

## Device policy

This change does not raise the guest-memory ceiling, allocate RAM, override Android memory pressure, force a display refresh rate, or alter guest-native frame cadence. The intended guest working-set ceiling remains 4 GiB and must be enforced by the native guest-memory owner before any game loader is connected.
