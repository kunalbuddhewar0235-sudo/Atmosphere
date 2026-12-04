# Phase 0.55 — Guest frame lifecycle foundation

## Scope and status

This phase adds a bounded, caller-driven lifecycle coordinator. It provides
explicit frame identities, associates multiple guest command batches with one
frame, tracks submission and backend completion as separate events, and
supports abort/reset behavior.

It is **not** a Horizon scheduler, NVN implementation, guest CPU executor,
nvhost scheduler, or Vulkan submission engine. No current runtime producer is
connected to this coordinator. The caller must supply authoritative lifecycle
events when those systems exist.

## API

`guest_frame_lifecycle.h` provides `GuestFrameLifecycle`:

- `beginFrame(profile, frameId)`: opens a frame using an explicit guest
  render profile and assigns a monotonically increasing frame ID.
- `registerCommandBatch(frameId, guestGpuVa, wordCount, batchId)`: associates
  one bounded command-batch descriptor with the currently open frame. It
  records metadata only; it does not parse or execute commands.
- `markBatchSubmitted(frameId, batchId)`: records a successful submission
  event supplied by the actual backend owner. Decoder success is not enough.
- `endFrame(frameId)`: closes guest frame production only after at least one
  registered batch has reached the submission boundary. GPU completion may
  still be pending.
- `markBatchCompleted(frameId, batchId)`: records a real backend completion
  event for a submitted batch.
- `abortFrame(frameId)`: closes an open frame, cancels batches that were
  never submitted, and retains already-submitted work until its completion
  callback arrives.
- `snapshot(frameId)`: returns a copy of the bounded lifecycle record.
- `reset()`: clears retained records without reusing frame or batch IDs.

A following guest frame may begin after the previous frame's production has
ended even while its GPU batches remain in flight. The bounded in-flight
record limit applies backpressure instead of discarding an incomplete frame.

## Lifecycle semantics

Frame production and GPU completion are deliberately distinct:

1. A frame begins from an external guest execution owner.
2. One or more command batches are registered to that frame.
3. Each batch is marked submitted only after the backend confirms submission.
4. The guest owner explicitly ends frame production.
5. Each submitted batch is marked completed only after a real backend
   completion event.
6. An aborted frame cancels only batches that never reached submission;
   already-submitted batches remain tracked until completion.

The coordinator does not infer a frame from a pushbuffer, swapchain present,
Android display refresh, host benchmark interval, or fence wait duration.

## Profile and display behavior

The coordinator retains `GuestRenderProfile` as supplied, including guest
render width/height, rational target FPS, and explicit dynamic-resolution
capability. It has no host display refresh input. A 30 FPS guest profile
therefore remains 30 FPS even when the Android display is configured for
120 Hz.

## Tests

The native regression test covers invalid profiles and batches, multiple
batches in one frame, submission ordering, end-before-submit rejection,
asynchronous completion after frame end, consecutive frames with GPU work
in flight, abort and cancellation, reset without ID reuse, guest profile
preservation, and bounded in-flight backpressure.

Both Android CI workflows compile and run this test using C++17 with
`-Wall -Wextra -Werror`.

## Not yet integrated

The coordinator is not called by `GuestDrawRuntime`, the Maxwell command
processor, or the Android Vulkan diagnostic loop. Those components do not
currently expose an authoritative guest scheduler/frame boundary or real
guest submission/completion lifecycle. Integrating it before such a producer
exists would fabricate semantics.

Next integration work requires a verified guest execution owner to supply
frame begin/end, batch registration, successful backend submission, and
completion events. Only then can completed guest-frame data be passed into
`GuestFrameTelemetry` and the advisory performance governor.
