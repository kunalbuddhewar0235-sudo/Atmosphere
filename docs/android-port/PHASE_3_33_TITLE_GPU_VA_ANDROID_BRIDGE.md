# Phase 3.33 — Android title GPU-VA bridge and resource-lifetime hardening

## Scope

This phase hardens the title-scoped GPU buffer cache and Vulkan resource submission cleanup, and exposes the existing Rust title GPU-VA mapping API through the Android JNI/Kotlin boundary.

## Implemented

- Allocation invalidation now compares the complete allocation owner identity, including the authenticated title-session namespace. Reused numeric memory handles and allocation generations from different title processes no longer evict one another's cached buffers.
- Host-side and Android regression coverage verifies that invalidating one title namespace leaves another title namespace's cache entry intact, and verifies same-allocation subrange matching.
- Vulkan resource submission cancellation/completion now allocates the resource-ID batch and attempts the atomic registry unpin before mutating the Rust submission tracker. The retained native owners remain available if those operations fail. If the tracker rejects the transition after the unpin, the code attempts to restore the pins before returning.
- Corrected a surface diagnostic counter that counted a queue submission twice during the interval between vkQueueSubmit and the next fence sample.
- Added JNI/Kotlin entry points for title-owned GPU-VA region add/reserve/free, guest GPU memory register/map/unmap/unregister, and generation/revision identity query.
- Android input validation rejects non-positive identifiers/sizes and invalid access flags before passing arguments to Rust.

## Boundaries and remaining work

This is a software GPU-VA metadata/readback bridge. It does not create Tegra hardware page tables, implement nvhost-AS/NVMap/MapBufferEx, or automatically translate Horizon GPU allocation events into the Rust map. The new JNI methods are callable APIs; they are not yet wired to Horizon allocation services.

The current Android ANativeWindow renderer loop still renders its existing diagnostic triangle. It does not call recordAuthenticatedTitlePushbufferDraws, and there is not yet a complete title-compatible pipeline resolver, Maxwell/NVN shader translation path, or integrated title queue-submit/fence-retention path. The Phase 3.32 draw-recording engine entrypoint remains an engine API, not a claim of game rendering.

The title session currently permits bounded CPU slices and software GPU-memory access only for already registered mappings. Full game execution, real title shader translation, hardware GPU address-space behavior, and Nothing Phone 3a device validation remain outstanding.

## Next milestone

Phase 3.34 should route Horizon GPU allocation/map/unmap events into the Rust title GPU-VA map, establish real title render-target and shader/pipeline translation, and invoke the authenticated-title draw recorder from the Android Vulkan frame loop. It must retain each draw report and guest-buffer lease through the corresponding submission fence, then release and collect only after that fence is observed complete. A controlled homebrew fixture should exercise the same path before attempting commercial titles.

## Validation

The Phase 3.33 exact-head workflow must pass both Rust/native validation and Android APK packaging/verification before merge. Device-level renderer and title execution validation is still required after the APK is installed on the Nothing Phone 3a.