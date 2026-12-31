# Phase 0.98 — Android host headroom and fixed 4 GiB guest resident budget

AndroidHostProfile samples total and currently available Android RAM, the Android low-memory threshold, and the low-memory signal through ActivityManager.MemoryInfo.

This Android build exposes one guest physical-memory configuration: **fixed 4 GiB retail mode**. Auto, 6 GiB and 8 GiB guest profiles have been removed. Android host RAM is not used to select a larger guest mode.

The runtime keeps two independent constraints:

- **Guest physical-memory ceiling:** fixed at 4 GiB for every title and every launch path.
- **Android resident backing ceiling:** the 4 GiB guest ceiling is further constrained by current Android availability, host reserve and low-memory state. Invalid samples and Android low-memory state fail closed. Guest backing remains sparse and lazy; a 4 GiB ceiling does not eagerly reserve 4 GiB of host RAM.

The existing Android trim callback can release cached, unmapped guest backing pages and lower the active guest backing ceiling without invalidating committed live guest pages.

This is a host-headroom plan plus guest allocator enforcement, not a guarantee against unrelated future Android allocations. Device memory pressure must continue to be observed during execution, and every real allocation must handle failure.
