#pragma once

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SubmissionTrackerOpaque SubmissionTrackerOpaque;

typedef struct SubmissionTrackerStatsFfi {
    uint64_t last_submitted_serial;
    uint64_t completed_serial;
    uint64_t outstanding_count;
    uint64_t prepared_count;
    uint64_t completed_out_of_order_count;
} SubmissionTrackerStatsFfi;

enum PeanutsVulkanSubmissionTrackerStatus {
    PEANUTS_SUBMISSION_TRACKER_OK = 0,
    PEANUTS_SUBMISSION_TRACKER_INVALID_ARGUMENT = -1,
    PEANUTS_SUBMISSION_TRACKER_SERIAL_OUT_OF_RANGE = -2,
    PEANUTS_SUBMISSION_TRACKER_SERIAL_ALREADY_RESERVED = -3,
    PEANUTS_SUBMISSION_TRACKER_RESERVATION_NOT_FOUND = -4,
    PEANUTS_SUBMISSION_TRACKER_COMPLETION_FOR_PREPARED = -5,
    PEANUTS_SUBMISSION_TRACKER_COMPLETION_OUT_OF_RANGE = -6,
    PEANUTS_SUBMISSION_TRACKER_COMPLETION_FOR_UNSUBMITTED = -7,
    PEANUTS_SUBMISSION_TRACKER_PREPARED_SUBMISSIONS_REMAIN = -8,
    PEANUTS_SUBMISSION_TRACKER_NOT_IDLE = -9
};

SubmissionTrackerOpaque* peanuts_vulkan_submission_tracker_create(void);
void peanuts_vulkan_submission_tracker_destroy(SubmissionTrackerOpaque* tracker);
int32_t peanuts_vulkan_submission_tracker_prepare(
    SubmissionTrackerOpaque* tracker, uint64_t serial);
int32_t peanuts_vulkan_submission_tracker_commit(
    SubmissionTrackerOpaque* tracker, uint64_t serial);
int32_t peanuts_vulkan_submission_tracker_cancel(
    SubmissionTrackerOpaque* tracker, uint64_t serial, uint64_t* completed_serial);
int32_t peanuts_vulkan_submission_tracker_mark_used(
    SubmissionTrackerOpaque* tracker, uint64_t serial);
int32_t peanuts_vulkan_submission_tracker_complete(
    SubmissionTrackerOpaque* tracker, uint64_t serial, uint64_t* completed_serial);
uint32_t peanuts_vulkan_submission_tracker_has_prepared(
    SubmissionTrackerOpaque* tracker);
int32_t peanuts_vulkan_submission_tracker_complete_all_after_device_idle(
    SubmissionTrackerOpaque* tracker, uint64_t* completed_serial);
int32_t peanuts_vulkan_submission_tracker_reset(SubmissionTrackerOpaque* tracker);
int32_t peanuts_vulkan_submission_tracker_get_stats(
    SubmissionTrackerOpaque* tracker, SubmissionTrackerStatsFfi* output);

#ifdef __cplusplus
}
#endif

#ifdef __cplusplus
static_assert(sizeof(SubmissionTrackerStatsFfi) == 40,
              "Rust submission tracker stats ABI mismatch");
#endif
