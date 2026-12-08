# Phase 0.91F — Concurrent Vulkan resource lifetime and teardown

## Implementation change

The resource manager now tracks exact completed submission serials separately from its contiguous completion watermark. A fence for serial N releases only the resources retained by serial N. Higher completed serials are held in an out-of-order completion set; the contiguous watermark advances only after every preceding serial has completed. Guest-buffer collection receives only the contiguous watermark.

This addresses a safety hole in the previous scalar completion implementation: completing serial 3 before serial 1 must not release resources retained by serial 1.

## Device test

The opt-in Phase 0.91F action creates three resource sets, each containing seven resource kinds: buffer allocation, image allocation, image view, sampler, render pass, framebuffer, and descriptor bundle. It prepares three command buffers and submits all three before waiting for completion.

When the device exposes an independent transfer-capable queue, serial 1 on the graphics queue is deliberately blocked by an unsignalled binary semaphore. Serials 2 and 3 are submitted on a second queue and complete first. The test collects serial 3 and then serial 2, requiring their resource graphs to expire while serial 1 remains alive and the contiguous completion watermark remains at zero. It then signals the gate, waits for serial 1, collects serial 1, and requires the contiguous watermark to advance through serials 2 and 3.

When the device exposes only one queue, the test submits three operations before waiting and performs reverse-order fence collection. That verifies exact-serial retirement and contiguous watermark behavior, but it does not claim that the GPU completed submissions out of order.

The manager is then reused for a fourth submission and a fresh resource graph.

## Rollback and teardown checks

Seven deterministic failure injections stop construction immediately after each successive resource group is adopted. The test drops all partial leases, destroys handles not yet adopted, and verifies that every adopted weak lease expires while the manager remains initialized. These are controlled construction-failure injections, not real Vulkan out-of-memory failures.

A final external sampler lease makes resetAfterDeviceIdle reject teardown with vulkanOwnedResourceLeasesStillOwned. Releasing the lease allows reset to succeed. The test does not destroy the manager while an external lease is still alive; the current contract requires owner leases to be released before VkDevice teardown.

## Scope and limitations

This validates per-submission lifetime tracking across multiple queue completion orders, the contiguous watermark used by guest buffers, deterministic partial-construction rollback, manager reuse after retirement, and the documented reset guard. It does not add production image or descriptor caches, inject driver OOM/device loss, enable Vulkan validation layers, or establish Switch game compatibility, NVN translation, or Tegra page-table semantics.
