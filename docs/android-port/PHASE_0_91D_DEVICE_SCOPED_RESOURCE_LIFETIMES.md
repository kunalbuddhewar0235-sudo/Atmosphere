# Phase 0.91D — Device-scoped Vulkan resource lifetimes

## Purpose

Extend the existing per-VkDevice resource owner beyond the guest-buffer and pipeline caches. The owner now provides typed lifetime groups for Vulkan objects that must be retired together, and it can pin those groups to a successful queue submission until a fence-confirmed completion serial is collected.

This is an ownership/lifetime foundation. It is not a general-purpose texture cache, image allocator, descriptor cache, or game renderer.

## Resource groups

VulkanDeviceResourceManager can adopt:

- buffer plus bound memory;
- image plus bound memory;
- image view, with optional retained dependencies;
- sampler;
- render pass;
- framebuffer, retaining its image-view and render-pass dependencies;
- descriptor pool, descriptor-set layout, and descriptor-set handle as one bundle, retaining the image-view/sampler or other supplied dependencies.

A VulkanResourceLease is a shared reference to one adopted object group. The group's destructor destroys its owned Vulkan handles in dependency-safe order. Parent groups retain their dependencies, so releasing an image/view/sampler owner reference does not destroy those resources while a framebuffer or descriptor bundle still refers to them.

The manager rejects dependencies or submission resources whose lifetime token belongs to a different manager/device.

## Submission retirement

Call markResourceSubmissionUsed only after vkQueueSubmit has succeeded. It retains the specified resource groups under a monotonically increasing submission serial. A caller may release its own leases without destroying an in-flight group. collectCompletedSubmission releases the manager's references only up through the serial that the caller has established as complete from a fence or equivalent primitive.

resetAfterDeviceIdle first waits for the borrowed device to become idle. It clears completed in-flight references, then refuses to reset if any external resource lease remains. This makes an ownership error observable rather than silently discarding the manager's ownership accounting.

The device is borrowed, not owned. The manager and resource groups must be destroyed or invalidated before the caller destroys VkDevice. A shared device-lifetime token prevents an outliving resource lease from issuing Vulkan destruction calls after its device owner has invalidated the token.

## Integration in this change

### Android surface renderer

- Swapchain VkImage handles remain owned by the swapchain and are never adopted as manager-owned image allocations.
- Views created over swapchain images are adopted as image-view objects.
- The render pass is adopted.
- Each framebuffer is adopted with its view and render-pass dependencies.
- The surface triangle vertex buffer and its bound memory are adopted as a buffer allocation.
- After a successful queue submit, the corresponding framebuffer and vertex-buffer leases are retained at that frame slot's serial.
- Waiting for that slot's fence advances completed serials; shutdown waits for device idle and collects the remaining submitted resources.
- Pipeline, pipeline layout and shader modules remain explicit renderer-owned objects and are destroyed after the renderer waits for device idle.

### Offscreen guest-draw renderer

- The offscreen color image/allocation, view, render pass, framebuffer and readback buffer/allocation are adopted.
- Guest vertex/index buffers remain under the existing GuestBufferCache.
- The successful draw submission marks the guest-buffer leases and adds the offscreen target/readback resource leases under the same serial.
- The fence completion and explicit lease release are required before manager reset.

### Texture upload / descriptor diagnostic

- Staging buffer/allocation, texture image/allocation, image view, sampler and descriptor bundle are adopted.
- The texture view retains the texture allocation.
- The descriptor bundle retains the view and sampler until the descriptor pool/layout bundle is destroyed.
- The diagnostic now checks that manager reset is rejected while the descriptor bundle still owns dependencies, then succeeds after those leases are released.

## Current boundaries and remaining work

- The manager is per VkDevice; the surface path and offscreen path create distinct devices and therefore do not share a manager instance.
- This adds typed lifetime ownership, not reusable image/texture/render-target/descriptor caches or allocation suballocation.
- The surface swapchain images, synchronization primitives, command pool/buffers, query pool, pipeline, pipeline layout and shader modules are not all managed by these new resource groups.
- Descriptor update/versioning policy, descriptor-set reuse, texture upload scheduling, image-layout tracking and render-target cache keys are not implemented here.
- The descriptor dependency diagnostic verifies object-lease retention and reset rejection; on-device execution is still required to validate driver behavior.
- No Nothing Phone 3a test, lifecycle stress run, or FIFO/MAILBOX schema-v2 benchmark is claimed by this source change. CI build success alone does not establish those results.
