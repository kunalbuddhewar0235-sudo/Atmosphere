# Phase 0.98 — Android RAM headroom and guest resident budget advisory

AndroidHostProfile samples total and currently available RAM, Android's low-memory threshold and low-memory signal through ActivityManager.MemoryInfo.

GuestMemoryBudget reserves the larger of Android's threshold and a 512 MiB minimum host headroom. Its advisory guest resident working set is bounded by current available RAM after the reserve and a hard 4 GiB cap. Invalid samples and Android low-memory state return zero. The host screen displays the sample; no memory is preallocated.

This is not allocator enforcement or a guarantee against future Android allocations. Re-sample before large allocations and handle allocation failure. No frame-rate/resolution policy or CPU affinity is changed.
