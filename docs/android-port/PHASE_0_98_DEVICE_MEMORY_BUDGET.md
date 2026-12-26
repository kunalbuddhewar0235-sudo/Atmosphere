# Phase 0.98 — Android host headroom and mode-aware guest resident budget

AndroidHostProfile samples total and currently available Android RAM, the Android low-memory threshold, and the low-memory signal through ActivityManager.MemoryInfo.

The guest-memory planner now separates two different ceilings:

- **Guest physical memory mode:** Auto / 4 GB / 6 GB / 8 GB. Auto resolves from guest-console physical-memory metadata when it is supplied; absent guest metadata conservatively selects the retail 4 GB profile. Android host RAM is never treated as Switch guest physical RAM.
- **Android resident backing ceiling:** the guest-mode ceiling is constrained by current Android availability and host reserve. Invalid samples and Android low-memory state fail closed. Guest backing remains sparse and lazy; calculating a 4/6/8 GB ceiling does not reserve that memory up front.

The existing Android trim callback can release cached, unmapped guest backing pages and lower the active guest backing ceiling without invalidating committed live guest pages.

This remains an advisory host-headroom plan plus guest allocator enforcement, not a guarantee against unrelated future Android allocations. Device memory pressure must continue to be observed during execution, and every real allocation must handle failure.
