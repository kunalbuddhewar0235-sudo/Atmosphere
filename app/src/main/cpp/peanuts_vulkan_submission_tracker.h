#pragma once

#include "peanuts_vulkan_submission_ffi.h"

#include <cstdint>

namespace peanuts::vulkan {

// Thin C++ adapter. Submission state is authoritative in Rust; the Vulkan
// manager retains the actual Vk-resource leases until the Rust watermark says
// their submission is safe to retire.
class VulkanSubmissionTracker {
public:
    VulkanSubmissionTracker()
        : handle_(peanuts_vulkan_submission_tracker_create()) {}

    ~VulkanSubmissionTracker() {
        if (handle_) peanuts_vulkan_submission_tracker_destroy(handle_);
    }

    VulkanSubmissionTracker(const VulkanSubmissionTracker&) = delete;
    VulkanSubmissionTracker& operator=(const VulkanSubmissionTracker&) = delete;

    bool valid() const { return handle_ != nullptr; }

    int32_t prepare(uint64_t serial) {
        return handle_
            ? peanuts_vulkan_submission_tracker_prepare(handle_, serial)
            : PEANUTS_SUBMISSION_TRACKER_INVALID_ARGUMENT;
    }

    int32_t commit(uint64_t serial) {
        return handle_
            ? peanuts_vulkan_submission_tracker_commit(handle_, serial)
            : PEANUTS_SUBMISSION_TRACKER_INVALID_ARGUMENT;
    }

    int32_t cancel(uint64_t serial, uint64_t& completedSerial) {
        return handle_
            ? peanuts_vulkan_submission_tracker_cancel(handle_, serial, &completedSerial)
            : PEANUTS_SUBMISSION_TRACKER_INVALID_ARGUMENT;
    }

    int32_t markUsed(uint64_t serial) {
        return handle_
            ? peanuts_vulkan_submission_tracker_mark_used(handle_, serial)
            : PEANUTS_SUBMISSION_TRACKER_INVALID_ARGUMENT;
    }

    int32_t complete(uint64_t serial, uint64_t& completedSerial) {
        return handle_
            ? peanuts_vulkan_submission_tracker_complete(handle_, serial, &completedSerial)
            : PEANUTS_SUBMISSION_TRACKER_INVALID_ARGUMENT;
    }

    bool hasPrepared() const {
        return !handle_ || peanuts_vulkan_submission_tracker_has_prepared(handle_) != 0;
    }

    int32_t completeAllAfterDeviceIdle(uint64_t& completedSerial) {
        return handle_
            ? peanuts_vulkan_submission_tracker_complete_all_after_device_idle(
                handle_, &completedSerial)
            : PEANUTS_SUBMISSION_TRACKER_INVALID_ARGUMENT;
    }

    int32_t reset() {
        return handle_
            ? peanuts_vulkan_submission_tracker_reset(handle_)
            : PEANUTS_SUBMISSION_TRACKER_INVALID_ARGUMENT;
    }

    bool stats(SubmissionTrackerStatsFfi& output) const {
        return handle_ &&
            peanuts_vulkan_submission_tracker_get_stats(handle_, &output) ==
                PEANUTS_SUBMISSION_TRACKER_OK;
    }

    uint64_t lastSubmittedSerial() const {
        SubmissionTrackerStatsFfi value{};
        return stats(value) ? value.last_submitted_serial : 0;
    }

    uint64_t completedSerial() const {
        SubmissionTrackerStatsFfi value{};
        return stats(value) ? value.completed_serial : 0;
    }

private:
    SubmissionTrackerOpaque* handle_ = nullptr;
};

} // namespace peanuts::vulkan
