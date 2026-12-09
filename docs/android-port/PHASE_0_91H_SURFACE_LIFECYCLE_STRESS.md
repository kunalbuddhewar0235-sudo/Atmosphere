# Phase 0.91H — Android Vulkan surface and swapchain lifecycle stress

## Purpose

Validate swapchain recreation, Android surface-object reacquisition, resize observation, exact resource retirement during recreation, and renderer shutdown while frame-slot submission leases remain recorded for collection.

The test uses the app's actual Android ANativeWindow surface renderer and its device-scoped Vulkan resource manager. It does not launch a separate mock renderer.

## Production recovery behavior

The sustained renderer now handles the following events:

- VK_ERROR_OUT_OF_DATE_KHR from image acquisition or presentation: wait for device idle, retire pending frame submission serials, create a replacement swapchain using oldSwapchain, rebuild swapchain image views, framebuffers and frame synchronization, then resume.
- VK_SUBOPTIMAL_KHR from acquisition or presentation: finish the accepted frame, recreate the swapchain, and continue.
- VK_ERROR_SURFACE_LOST_KHR from acquisition or presentation: wait for device idle, retire pending frame submissions, destroy the old swapchain and its dependent resources, destroy the old VkSurfaceKHR so it releases the ANativeWindow, then create the replacement VkSurfaceKHR. Verify that the existing graphics/present queue family supports the new surface, create its swapchain and renderer resources, and continue. Creating the new surface before destroying the old one can return VK_ERROR_NATIVE_WINDOW_IN_USE_KHR on Android.
- Android window-size changes: compare the live ANativeWindow dimensions on the render loop; when they change, rebuild the swapchain using the surface's current capabilities and extent.

The rebuild path waits for device idle, collects every exact pending submission serial, releases framebuffer leases before image-view/render-pass leases, destroys old command/synchronization objects, creates the replacement swapchain, rebuilds image views/framebuffers/pipeline and per-frame sync objects, then resumes rendering. The vertex allocation and device resource manager remain alive across swapchain recreations.

## Bounded device test

The opt-in Phase 0.91H button runs the real renderer for eight seconds and requests three controlled lifecycle cycles:

1. Rebuild the swapchain on the same VkSurfaceKHR using oldSwapchain.
2. After device idle and exact submission retirement, destroy the old swapchain and its dependent resources, destroy the old VkSurfaceKHR to release the ANativeWindow, then create the replacement VkSurfaceKHR from that same ANativeWindow and build its swapchain. The test must never have two live Android VkSurfaceKHR objects owning the same native window.
3. Rebuild the swapchain again on the reacquired surface.

These controlled cycles occur after successful frame submissions so the test can observe frame-slot submission lease records before the renderer waits idle and retires them. At normal shutdown, it also counts frame-slot submission records that have not yet been collected before the final device-idle wait and collection.

The renderer additionally watches the real ANativeWindow size and supports recovery if the driver itself returns OUT_OF_DATE or SURFACE_LOST. The test does not manipulate the Activity's view geometry. The app is locked to landscape, so resizeEventsObserved can legitimately remain zero during this short test unless Android delivers an actual window-size change. Likewise, surfaceLostRecoveries and outOfDateRecoveries count only driver-returned Vulkan results.

## Expected device report

A successful controlled test must report:

- lifecycleCyclesCompleted = 3;
- forcedSwapchainRecreations = 2;
- forcedSurfaceRecreations = 1;
- pendingSubmissionsAtRecreation greater than zero (uncollected frame-slot submission lease records);
- rendererTeardownPendingSubmissions greater than zero (uncollected frame-slot submission lease records at shutdown);
- no Vulkan error that prevents the renderer from resuming and shutting down cleanly.

The report separately records unsignalledFencesAtRecreation and unsignalledFencesAtShutdown. These are actual VK_NOT_READY fence observations. They can be zero on a fast GPU even when the renderer still has submission lease records awaiting its normal collection path; the lease-record counters must not be interpreted as proof that the GPU was still executing at that instant.

The report distinguishes:
- swapchainRecreations — total successful swapchain rebuilds, including forced, resize and error-recovery rebuilds;
- surfaceRecreations — successful VkSurfaceKHR reacquisitions;
- resizeEventsObserved — actual ANativeWindow size changes observed;
- outOfDateRecoveries and surfaceLostRecoveries — only driver-returned errors;
- recreationDeviceIdleRetirements — exact submission serials collected at recreation;
- surfaceResourceSubmissionFrameFenceRetirements — serials collected from their corresponding frame-slot fences;
- surfaceResourceSubmissionDeviceIdleRetirements — serials collected during final renderer shutdown;
- unsignalledFencesAtRecreation and unsignalledFencesAtShutdown — frame fences observed in VK_NOT_READY state before the corresponding device-idle wait.

A forced VkSurfaceKHR destroy/recreate is a controlled reacquisition test; it is not an injected VK_ERROR_SURFACE_LOST_KHR event. The test does not claim that the driver lost the surface unless surfaceLostRecoveries is nonzero.

## Limits

The controlled surface reacquisition reuses the same Android ANativeWindow and Vulkan device. It validates VkSurfaceKHR and swapchain lifecycle ownership, not Activity process death or Android Surface destruction/recreation by the window manager. Actual resize events are observed but are not forcibly injected. Actual OUT_OF_DATE and SURFACE_LOST recovery branches are implemented, but these errors are not artificially injected. No real device-loss or out-of-memory injection is performed.

This remains a diagnostic triangle renderer. It is not a live Nintendo Switch workload, a guest render-target test, or evidence of commercial game compatibility, NVN translation, or Tegra GPU virtual-memory correctness.
