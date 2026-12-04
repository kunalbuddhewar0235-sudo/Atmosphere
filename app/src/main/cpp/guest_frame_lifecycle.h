#pragma once

#include "guest_frame_telemetry.h"

#include <cstddef>
#include <cstdint>
#include <deque>
#include <limits>
#include <vector>

namespace peanuts::runtime {

// Host-side lifecycle bookkeeping for a future guest execution owner.
// This component does not schedule Horizon threads, submit Vulkan work, or
// infer frame boundaries from pushbuffer calls. Its caller must supply the
// authoritative guest frame and GPU completion events.
class GuestFrameLifecycle {
public:
    enum class BatchState { REGISTERED, SUBMITTED, COMPLETED, CANCELLED };
    enum class FrameState { OPEN, ENDED, ABORTED };

    struct BatchSnapshot {
        uint64_t batchId = 0;
        uint64_t guestGpuVa = 0;
        size_t wordCount = 0;
        BatchState state = BatchState::REGISTERED;
    };

    struct FrameSnapshot {
        uint64_t frameId = 0;
        GuestRenderProfile profile{};
        FrameState state = FrameState::OPEN;
        size_t batchCount = 0;
        size_t submittedBatchCount = 0;
        size_t completedBatchCount = 0;
        size_t cancelledBatchCount = 0;
        std::vector<BatchSnapshot> batches;
        bool allGpuWorkCompleted = false;
    };

    explicit GuestFrameLifecycle(size_t maxInFlightFrames = 4,
                                 size_t maxBatchesPerFrame = 4096)
        : maxInFlightFrames_(maxInFlightFrames == 0 ? 1 : maxInFlightFrames),
          maxBatchesPerFrame_(maxBatchesPerFrame == 0 ? 1 : maxBatchesPerFrame) {}

    bool beginFrame(const GuestRenderProfile& profile, uint64_t& frameId) {
        frameId = 0;
        if (activeFrameId_ != 0 || !profile.valid() ||
            nextFrameId_ == std::numeric_limits<uint64_t>::max()) {
            return false;
        }
        pruneCompletedFrames();
        if (frames_.size() >= maxInFlightFrames_) return false;

        FrameRecord record{};
        record.snapshot.frameId = nextFrameId_++;
        record.snapshot.profile = profile;
        record.snapshot.state = FrameState::OPEN;
        frameId = record.snapshot.frameId;
        frames_.push_back(record);
        activeFrameId_ = frameId;
        return true;
    }

    // Registers a command batch with the current guest frame. This records
    // ownership only; it does not parse, execute, or submit the pushbuffer.
    bool registerCommandBatch(uint64_t frameId, uint64_t guestGpuVa,
                              size_t wordCount, uint64_t& batchId) {
        batchId = 0;
        FrameRecord* frame = findFrame(frameId);
        if (frame == nullptr || frameId != activeFrameId_ ||
            frame->snapshot.state != FrameState::OPEN ||
            guestGpuVa == 0 || wordCount == 0 ||
            frame->snapshot.batches.size() >= maxBatchesPerFrame_ ||
            nextBatchId_ == std::numeric_limits<uint64_t>::max()) {
            return false;
        }

        BatchSnapshot batch{};
        batch.batchId = nextBatchId_++;
        batch.guestGpuVa = guestGpuVa;
        batch.wordCount = wordCount;
        batch.state = BatchState::REGISTERED;
        frame->snapshot.batches.push_back(batch);
        frame->snapshot.batchCount = frame->snapshot.batches.size();
        batchId = batch.batchId;
        return true;
    }

    // Called by the actual submission owner after it has successfully
    // submitted this batch. A parser success is not a submission event.
    bool markBatchSubmitted(uint64_t frameId, uint64_t batchId) {
        FrameRecord* frame = findFrame(frameId);
        BatchSnapshot* batch = findBatch(frame, batchId);
        if (frame == nullptr || batch == nullptr ||
            frame->snapshot.state != FrameState::OPEN ||
            batch->state != BatchState::REGISTERED) {
            return false;
        }
        batch->state = BatchState::SUBMITTED;
        ++frame->snapshot.submittedBatchCount;
        return true;
    }

    // Guest frame production is ended explicitly by the guest execution
    // owner. All registered batches must have reached the submit boundary.
    // GPU completion may arrive later and is tracked independently.
    bool endFrame(uint64_t frameId) {
        FrameRecord* frame = findFrame(frameId);
        if (frame == nullptr || frameId != activeFrameId_ ||
            frame->snapshot.state != FrameState::OPEN ||
            frame->snapshot.batchCount == 0 ||
            frame->snapshot.submittedBatchCount != frame->snapshot.batchCount) {
            return false;
        }
        frame->snapshot.state = FrameState::ENDED;
        activeFrameId_ = 0;
        updateCompletion(*frame);
        return true;
    }

    // Called only when the GPU/backend reports completion for a previously
    // submitted batch. No fence wait or synthetic timing is generated here.
    bool markBatchCompleted(uint64_t frameId, uint64_t batchId) {
        FrameRecord* frame = findFrame(frameId);
        BatchSnapshot* batch = findBatch(frame, batchId);
        if (frame == nullptr || batch == nullptr ||
            batch->state != BatchState::SUBMITTED) {
            return false;
        }
        batch->state = BatchState::COMPLETED;
        ++frame->snapshot.completedBatchCount;
        updateCompletion(*frame);
        return true;
    }

    bool abortFrame(uint64_t frameId) {
        FrameRecord* frame = findFrame(frameId);
        if (frame == nullptr || frameId != activeFrameId_ ||
            frame->snapshot.state != FrameState::OPEN) {
            return false;
        }
        frame->snapshot.state = FrameState::ABORTED;
        for (auto& batch : frame->snapshot.batches) {
            if (batch.state == BatchState::REGISTERED) {
                batch.state = BatchState::CANCELLED;
                ++frame->snapshot.cancelledBatchCount;
            }
        }
        activeFrameId_ = 0;
        updateCompletion(*frame);
        return true;
    }

    bool snapshot(uint64_t frameId, FrameSnapshot& output) const {
        const FrameRecord* frame = findFrame(frameId);
        if (frame == nullptr) return false;
        output = frame->snapshot;
        return true;
    }

    uint64_t activeFrameId() const { return activeFrameId_; }
    size_t retainedFrameCount() const { return frames_.size(); }

    // Clears lifecycle records but never reuses frame or batch identifiers,
    // preventing stale asynchronous completions from aliasing a new session.
    void reset() {
        frames_.clear();
        activeFrameId_ = 0;
    }

private:
    struct FrameRecord { FrameSnapshot snapshot{}; };

    FrameRecord* findFrame(uint64_t frameId) {
        for (auto& frame : frames_)
            if (frame.snapshot.frameId == frameId) return &frame;
        return nullptr;
    }

    const FrameRecord* findFrame(uint64_t frameId) const {
        for (const auto& frame : frames_)
            if (frame.snapshot.frameId == frameId) return &frame;
        return nullptr;
    }

    static BatchSnapshot* findBatch(FrameRecord* frame, uint64_t batchId) {
        if (frame == nullptr) return nullptr;
        for (auto& batch : frame->snapshot.batches)
            if (batch.batchId == batchId) return &batch;
        return nullptr;
    }

    static void updateCompletion(FrameRecord& frame) {
        frame.snapshot.allGpuWorkCompleted =
            frame.snapshot.completedBatchCount +
                frame.snapshot.cancelledBatchCount == frame.snapshot.batchCount;
    }

    void pruneCompletedFrames() {
        while (!frames_.empty() &&
               frames_.size() >= maxInFlightFrames_ &&
               frames_.front().snapshot.state != FrameState::OPEN &&
               frames_.front().snapshot.allGpuWorkCompleted) {
            frames_.pop_front();
        }
    }

    size_t maxInFlightFrames_;
    size_t maxBatchesPerFrame_;
    uint64_t nextFrameId_ = 1;
    uint64_t nextBatchId_ = 1;
    uint64_t activeFrameId_ = 0;
    std::deque<FrameRecord> frames_;
};

} // namespace peanuts::runtime
