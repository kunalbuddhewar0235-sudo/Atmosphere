# Phase 0.91F — Concurrent Vulkan resource lifetime and teardown

## Corrected semaphore and serial ordering

The initial device attempt exposed a test bug: it submitted a binary semaphore wait before submitting the corresponding signal operation. Vulkan requires the binary signal operation to be submitted before the wait. The corrected test submits resource-bearing serials 2 and 3 to the transfer queue, submits the gate signal after them on that queue, and only then submits serial 1 on the graphics queue waiting on the gate. This keeps the wait valid and ensures serial 1 cannot execute before the earlier transfer-queue work.

## Manager completion model

The resource manager separately tracks outstanding submission serials and exact completed serials. Resource submissions may be registered out of order because independent queues do not provide a single global execution order. A fence retires only its own exact serial. The contiguous completion watermark advances only when every serial before it has completed; guest-buffer collection receives only this watermark.

## Device test

The opt-in Phase 0.91F action creates three resource sets, each containing seven resource kinds: buffer allocation, image allocation, image view, sampler, render pass, framebuffer, and descriptor bundle. It prepares three command buffers and submits all three before waiting for completion.

Serials 2 and 3 execute on a transfer-capable queue, followed by a binary semaphore signal. Serial 1 executes on the graphics queue and waits on that semaphore. The test waits for serial 3, collects serial 3 and then serial 2, and checks that their resource graphs are released while serial 1 remains retained and the contiguous completion watermark remains at zero. It then waits for serial 1, collects it, and requires the watermark to advance through serials 2 and 3.

When the device exposes a second queue or a separate transfer queue, the gate crosses queues. Otherwise the same valid signal-before-wait ordering uses the graphics queue and is reported as the single-queue fallback.

The manager is then reused for a fourth submission and a fresh resource graph.

## Rollback and teardown checks

Seven deterministic failure injections stop construction immediately after each successive resource group is adopted. The test drops all partial leases, destroys handles not yet adopted, and verifies that every adopted weak lease expires while the manager remains initialized. These are controlled construction-failure injections, not real Vulkan out-of-memory failures.

A final external sampler lease makes resetAfterDeviceIdle reject teardown with vulkanOwnedResourceLeasesStillOwned. Releasing the lease allows reset to succeed. The test does not destroy the manager while an external lease is still alive; the current contract requires owner leases to be released before VkDevice teardown.

## Scope and limitations

This validates per-submission lifetime tracking across multiple queue completion orders, the contiguous watermark used by guest buffers, deterministic partial-construction rollback, manager reuse after retirement, and the documented reset guard. It does not add production image or descriptor caches, inject driver OOM/device loss, enable Vulkan validation layers, or establish Switch game compatibility, NVN translation, or Tegra page-table semantics.
