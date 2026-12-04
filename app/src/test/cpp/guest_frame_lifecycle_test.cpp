#include "guest_frame_lifecycle.h"

#include <cassert>
#include <cstdint>

using peanuts::runtime::GuestFrameLifecycle;
using peanuts::runtime::GuestRenderProfile;

int main() {
    GuestFrameLifecycle lifecycle(3, 4);
    const GuestRenderProfile guest30{1280, 720, 30, 1, false};
    const GuestRenderProfile guest60{1920, 1080, 60, 1, true};

    uint64_t frame1 = 0;
    assert(!lifecycle.beginFrame({}, frame1));
    assert(frame1 == 0);
    assert(lifecycle.beginFrame(guest30, frame1));
    assert(frame1 != 0 && lifecycle.activeFrameId() == frame1);

    uint64_t batch1 = 0;
    uint64_t batch2 = 0;
    assert(!lifecycle.registerCommandBatch(frame1, 0, 4, batch1));
    assert(!lifecycle.registerCommandBatch(frame1, 0x1000, 0, batch1));
    assert(lifecycle.registerCommandBatch(frame1, 0x1000, 16, batch1));
    assert(lifecycle.registerCommandBatch(frame1, 0x2000, 8, batch2));
    assert(batch1 != 0 && batch2 > batch1);
    assert(!lifecycle.endFrame(frame1)); // both batches must be submitted
    assert(!lifecycle.markBatchSubmitted(frame1, batch1 + 100));
    assert(lifecycle.markBatchSubmitted(frame1, batch1));
    assert(!lifecycle.markBatchSubmitted(frame1, batch1)); // no double submit
    assert(lifecycle.markBatchSubmitted(frame1, batch2));
    assert(lifecycle.endFrame(frame1));
    assert(lifecycle.activeFrameId() == 0);

    GuestFrameLifecycle::FrameSnapshot snapshot{};
    assert(lifecycle.snapshot(frame1, snapshot));
    assert(snapshot.state == GuestFrameLifecycle::FrameState::ENDED);
    assert(snapshot.batchCount == 2 && snapshot.submittedBatchCount == 2);
    assert(snapshot.completedBatchCount == 0 && !snapshot.allGpuWorkCompleted);
    assert(snapshot.profile.renderWidth == 1280);
    assert(snapshot.profile.targetFpsNumerator == 30);
    assert(!snapshot.profile.dynamicResolutionSupported);

    // A subsequent guest frame can begin while the prior frame is still
    // in flight on the GPU. Host 120 Hz is intentionally not an input.
    uint64_t frame2 = 0;
    assert(lifecycle.beginFrame(guest60, frame2));
    assert(frame2 > frame1);
    uint64_t batch3 = 0;
    assert(lifecycle.registerCommandBatch(frame2, 0x3000, 4, batch3));
    assert(lifecycle.markBatchSubmitted(frame2, batch3));
    assert(lifecycle.endFrame(frame2));
    assert(lifecycle.markBatchCompleted(frame1, batch1));
    assert(lifecycle.markBatchCompleted(frame1, batch2));
    assert(!lifecycle.markBatchCompleted(frame1, batch2));
    assert(lifecycle.snapshot(frame1, snapshot));
    assert(snapshot.completedBatchCount == 2 && snapshot.allGpuWorkCompleted);

    // Completion can arrive after the guest has ended frame production.
    assert(lifecycle.markBatchCompleted(frame2, batch3));
    assert(lifecycle.snapshot(frame2, snapshot));
    assert(snapshot.profile.renderWidth == 1920);
    assert(snapshot.profile.targetFpsNumerator == 60);
    assert(snapshot.profile.dynamicResolutionSupported);
    assert(snapshot.allGpuWorkCompleted);

    // Abort cancels batches that were never submitted, but preserves
    // already-submitted work until its real completion callback arrives.
    uint64_t frame3 = 0;
    assert(lifecycle.beginFrame(guest30, frame3));
    uint64_t submitted = 0;
    uint64_t neverSubmitted = 0;
    assert(lifecycle.registerCommandBatch(frame3, 0x4000, 4, submitted));
    assert(lifecycle.registerCommandBatch(frame3, 0x5000, 4, neverSubmitted));
    assert(lifecycle.markBatchSubmitted(frame3, submitted));
    assert(lifecycle.abortFrame(frame3));
    assert(!lifecycle.registerCommandBatch(frame3, 0x6000, 4, batch1));
    assert(!lifecycle.markBatchSubmitted(frame3, neverSubmitted));
    assert(lifecycle.snapshot(frame3, snapshot));
    assert(snapshot.state == GuestFrameLifecycle::FrameState::ABORTED);
    assert(snapshot.cancelledBatchCount == 1 && !snapshot.allGpuWorkCompleted);
    assert(lifecycle.markBatchCompleted(frame3, submitted));
    assert(lifecycle.snapshot(frame3, snapshot));
    assert(snapshot.allGpuWorkCompleted);

    // Reset drops lifecycle records without reusing identifiers, so stale
    // asynchronous completion IDs cannot alias a later frame.
    const uint64_t oldFrameId = frame3;
    lifecycle.reset();
    assert(lifecycle.retainedFrameCount() == 0);
    assert(!lifecycle.snapshot(oldFrameId, snapshot));
    uint64_t frame4 = 0;
    assert(lifecycle.beginFrame(guest30, frame4));
    assert(frame4 > oldFrameId);
    assert(!lifecycle.markBatchCompleted(oldFrameId, submitted));
    assert(lifecycle.abortFrame(frame4));

    // Bounded in-flight records apply backpressure instead of silently
    // discarding frames whose GPU completion has not arrived.
    GuestFrameLifecycle bounded(1, 2);
    uint64_t pendingFrame = 0;
    assert(bounded.beginFrame(guest30, pendingFrame));
    uint64_t pendingBatch = 0;
    assert(bounded.registerCommandBatch(pendingFrame, 0x7000, 4, pendingBatch));
    assert(bounded.markBatchSubmitted(pendingFrame, pendingBatch));
    assert(bounded.endFrame(pendingFrame));
    uint64_t blockedFrame = 0;
    assert(!bounded.beginFrame(guest30, blockedFrame));
    assert(bounded.markBatchCompleted(pendingFrame, pendingBatch));
    assert(bounded.beginFrame(guest30, blockedFrame));
    assert(blockedFrame > pendingFrame);

    return 0;
}
