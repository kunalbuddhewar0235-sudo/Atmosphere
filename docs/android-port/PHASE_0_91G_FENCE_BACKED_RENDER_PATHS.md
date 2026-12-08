# Phase 0.91G — Fence-backed resource submission in Vulkan render paths

## Purpose

Move typed Vulkan resource retention to the safe side of vkQueueSubmit: reserve and retain leases before queue submission, commit the reservation only after Vulkan accepts the submission, and cancel it when the queue does not accept the work. Fence completion is then collected against the exact submission serial.

This phase integrates the device-scoped resource manager into the app's actual Vulkan diagnostic rendering paths. It is not a Nintendo Switch game-rendering integration.

## Resource manager transaction API

- prepareResourceSubmission(serial, resources, error) pins the resource leases and reserves the serial before queue submission.
- commitResourceSubmission(serial, error) converts the prepared reservation to an accepted, in-flight submission without allocating new resource storage.
- cancelPreparedResourceSubmission(serial, error) releases a reservation when the queue has not accepted the submission. If higher serials were already accepted, cancellation closes the resulting serial gap in the contiguous completion watermark.
- collectCompletedSubmission(serial, error) rejects attempts to collect a still-prepared serial. Only committed submissions can be fence-collected.
- markResourceSubmissionUsed remains available as a compatibility helper for synthetic tests that register a submission after acceptance; the production render paths use the prepare/commit/cancel sequence.

## Integrated paths

### Offscreen indexed Vulkan draw

The offscreen guest-buffer draw diagnostic performs a preflight reservation, verifies that a prepared serial cannot be collected, cancels that unused reservation, and then reuses the serial for the real draw. It prepares framebuffer, image, view, render-pass and readback leases before vkQueueSubmit, commits after queue acceptance, and collects only after its fence signals. The existing guest-buffer draw report is marked after submission acceptance. The diagnostic JSON exposes the pre-submit reservation, early-collection rejection, cancellation and commit results.

### Texture upload and sampling

The texture path reserves staging-buffer and texture-allocation leases before the copy submission, cancels if vkQueueSubmit fails, commits after the queue accepts the copy, and releases the in-flight retention only after the upload fence signals. Its report exposes reservation, commit and fence-collection results.

### Swapchain surface renderer

Each frame reserves its framebuffer (which retains the swapchain image view and render pass) and the surface vertex-buffer allocation before vkQueueSubmit. A successful queue submission commits the reservation and records its serial in the matching frame slot. A failed queue submission cancels the prepared reservation. When the frame-slot fence signals, the exact serial is collected. At shutdown, vkDeviceWaitIdle provides the completion proof and the renderer collects the remaining recorded frame-slot serials before resource teardown. The surface report distinguishes frame-fence retirements from device-idle shutdown retirements.

## On-device verification

Run RUN VULKAN & MAXWELL DEVICE DIAGNOSTICS. The offscreen Vulkan render result must report all four reservation/commit checks as true; the Vulkan resources result must report pre-submit preparation, post-accept commit and fence collection as true.

Then run the SUSTAINED VULKAN TRIANGLE TEST. On an error-free run, prepared reservations should equal committed reservations, cancelled reservations should be zero, and frame-fence retirements plus device-idle shutdown retirements should equal committed submissions.

## Limits

These are Android Vulkan rendering and resource-lifecycle diagnostics. The offscreen indexed draw consumes synthetic guest-buffer fixtures; the surface renderer draws its diagnostic triangle; the texture path validates a synthetic texture upload. They do not demonstrate a real guest game, complete Horizon services, NVN translation, shader translation for commercial titles, Tegra GPU virtual-memory semantics, or Switch game compatibility. No real driver OOM or device-loss fault injection is added in this phase.
