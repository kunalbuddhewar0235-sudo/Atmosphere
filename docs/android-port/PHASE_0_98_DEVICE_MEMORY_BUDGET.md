# Phase 0.98 — Android RAM headroom and guest resident budget advisory

AndroidHostProfile samples total and currently available RAM, Android's low-memory threshold and low-memory signal through ActivityManager.MemoryInfo.

GuestMemoryBudget preserves Android host headroom and low-memory refusal, then caps resident backing at the exact 3,285 MiB Switch 1 ApplicationPool from Atmosphere-NX's standard 4 GiB arrangement. The Switch DRAM model is 4 GiB; the 507 MiB base AppletPool and firmware-23.0.0+ adjustments (40 MiB extra system memory plus optional 16 MiB KTrace) are separate pools. A guest may map within the 3,285 MiB logical title pool while Android's current sample independently limits committed 4 KiB host pages. Invalid samples and Android low-memory state return zero; no memory is eagerly reserved.

This is not allocator enforcement or a guarantee against future Android allocations. Re-sample before large allocations and handle allocation failure. No frame-rate/resolution policy or CPU affinity is changed.
