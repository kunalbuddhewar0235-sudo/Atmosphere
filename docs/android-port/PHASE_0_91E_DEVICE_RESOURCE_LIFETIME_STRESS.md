# Phase 0.91E — Device-side Vulkan resource lifetime stress

## Purpose

Validate the typed VulkanDeviceResourceManager lifetime graph on a real Android Vulkan device under repeated create, submit, owner-release, fence-completion and collection cycles. This is a bounded diagnostic, not a production cache or a Switch game workload.

## Test workload

The opt-in Android screen action runs 32 cycles. Each cycle creates and adopts seven typed groups:

1. buffer plus bound memory;
2. image plus bound memory;
3. image view retaining the image allocation;
4. sampler;
5. render pass;
6. framebuffer retaining its view and render pass;
7. descriptor bundle retaining its view and sampler.

Each cycle records and submits a small Vulkan command buffer that transitions an image to GENERAL, clears it through a render pass, and fills a 256-byte transfer-destination buffer. After vkQueueSubmit succeeds, the test marks the buffer, framebuffer and descriptor bundle against a monotonically increasing submission serial.

The test then drops all caller-owned leases before waiting for the fence. Weak references must show that all seven groups remain alive while the manager retains the in-flight submission. After vkWaitForFences succeeds, the test collects the completed serial; all seven weak references must then expire, proving that transitive view/image, framebuffer/render-pass and descriptor/view/sampler ownership was released.

## Negative and cleanup checks

- A live external owner lease must cause resetAfterDeviceIdle to reject with vulkanOwnedResourceLeasesStillOwned, without de-initializing the manager.
- A null image-view handle must be rejected without producing an output lease.
- A lease created by one resource manager must be rejected by a second manager, even when both managers borrow the same VkDevice.
- Every successful queue submission must be tracked with the expected serial, and collection must advance the completion serial.
- Final device-idle reset must succeed after all in-flight groups have been collected.

The test is bounded to 32 small images (8 × 8 RGBA8), 32 small buffers (256 bytes), and one command buffer/fence at a time. It performs no sustained rendering loop and does not run during application startup.

## Limits

This test verifies resource-manager ownership and fence-gated destruction for the seven currently supported resource kinds. It does not inject Vulkan out-of-memory or driver/device-loss faults, enable validation layers, exercise concurrent resource-manager callers, or prove that an unused descriptor bundle was consumed by a shader. It is a synthetic device diagnostic, not a live Switch workload, Tegra page-table implementation, NVN translation, or game-compatibility test.
