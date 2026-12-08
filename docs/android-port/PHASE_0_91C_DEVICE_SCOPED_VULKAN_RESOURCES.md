# Phase 0.91C — Device-scoped Vulkan resource manager foundation

## Objective

Stop constructing unrelated guest-buffer and pipeline-cache owners inside the offscreen guest-draw path. Establish one device-scoped owner for reusable guest Vulkan buffers, graphics-pipeline cache and submission-retirement serials.

## Implementation

New `VulkanDeviceResourceManager`:

- is constructed for one `VkPhysicalDevice` and `VkDevice`;
- owns a `GuestBufferCache` and `PipelineCache`;
- validates monotonically increasing non-zero submission serials;
- marks exact draw-buffer leases as used only after successful queue submission;
- accepts completion serials only when they are monotonic and do not exceed the last submitted serial;
- collects retired guest buffers only up to the caller-confirmed completed serial;
- waits for `vkDeviceWaitIdle` before explicit resource reset;
- refuses reset if external guest-buffer leases remain.

The offscreen Phase 0.90 guest-draw path now uses this manager for pipeline-cache creation, guest-buffer acquisition, submission marking, fence completion and retirement.

The Vulkan device is borrowed, not owned. The caller must keep it alive longer than the manager. Both JNI renderers now enforce that destruction order: offscreen local declaration order and surface cleanup explicitly destroy the manager before the device.

## Current integration boundary

Integrated:

- device-scoped guest vertex/index buffer cache;
- device-scoped Vulkan pipeline cache;
- Android `ANativeWindow` triangle pipeline creation through the manager-owned Vulkan pipeline cache;
- surface-run teardown destroys the resource manager after device idle and before `vkDestroyDevice`;
- submission serial tracking;
- fence-confirmed collection and explicit device-idle reset;
- the synthetic guest-buffer indexed-draw diagnostic.

Not yet integrated:

- Android `ANativeWindow` guest-buffer-cache use (the surface diagnostic still owns its synthetic vertex buffer directly);
- shared image/texture/render-target and descriptor managers;
- persistent device/context reuse across independent JNI calls;
- live guest workload rendering.

The existing image and texture diagnostic paths still have their own Vulkan object setup. The surface renderer uses the manager-owned pipeline-cache object, but its synthetic vertex buffer and swapchain images remain owned by the surface renderer. The next resource-pipeline work must migrate those objects without breaking the current standalone diagnostics.

## Validation

- Android CMake compiles `vulkan_device_resources.cpp`.
- Phase 0.90 offscreen draw exercises the manager on the target device.
- The draw submission serial is marked after `vkQueueSubmit`.
- The old cache revisions remain alive before fence completion and are collected after the fence and lease release.
- Explicit reset waits for device idle and rejects outstanding leases.
- Full CI and device regression tests remain required.

## Explicit limitations

This is a device-scoped owner foundation, not yet the complete production Vulkan resource pipeline. It does not claim that Switch guest rendering is integrated into the Android surface or that real game content can render.
