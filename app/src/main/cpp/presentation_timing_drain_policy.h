#pragma once
#include <cstdint>

namespace peanuts::presentation {

enum class PresentationTimingDrainMode {
 Fifo,
 Mailbox
};

// Shared by the renderer and its regression test; report metadata must use this
// native value rather than maintaining a second, potentially stale constant.
inline constexpr uint64_t kRetirementTimingPollDeferralMilliseconds=50;

inline bool presentIdFeatureShouldBeQueried(
    bool physicalDeviceFeatures2Available,bool extensionSupported) {
 return physicalDeviceFeatures2Available&&extensionSupported;
}

inline bool presentWaitFeatureShouldBeQueried(
    bool physicalDeviceFeatures2Available,
    bool presentIdExtensionSupported,bool presentWaitExtensionSupported) {
 // VK_KHR_present_wait depends on VK_KHR_present_id.
 return physicalDeviceFeatures2Available&&presentIdExtensionSupported&&
        presentWaitExtensionSupported;
}

inline bool presentIdCanBeEnabled(bool extensionSupported,bool featureSupported) {
 return extensionSupported&&featureSupported;
}

inline bool presentWaitCanBeEnabled(
    bool presentIdEnabled,bool extensionSupported,bool featureSupported) {
 // VK_KHR_present_wait depends on VK_KHR_present_id.
 return presentIdEnabled&&extensionSupported&&featureSupported;
}

inline bool presentationRetirementEventComplete(
    bool timingDrainComplete,
    bool presentWaitSupported,
    bool presentWaitAttempted,
    bool presentWaitCompleted) {
 if(!timingDrainComplete)return false;
 return !presentWaitSupported||(presentWaitAttempted&&presentWaitCompleted);
}

// Count only fences whose queue submissions are still tracked. A fence may
// legitimately be unsignalled immediately before vkDeviceWaitIdle; it must be
// signalled after a successful device-idle wait for every completed submission.
inline bool shutdownFenceShouldBeCounted(
    bool submissionTracked,bool fenceExists,bool fenceNotReady) {
 return submissionTracked&&fenceExists&&fenceNotReady;
}

inline bool shutdownFenceStateValidated(
    bool deviceWaitIdleSucceeded,
    uint64_t unsignalledFencesAfterIdle,
    uint64_t fenceStatusQueryFailuresAfterIdle,
    uint64_t trackedSubmissionsMissingFence) {
 return deviceWaitIdleSucceeded&&unsignalledFencesAfterIdle==0&&
        fenceStatusQueryFailuresAfterIdle==0&&trackedSubmissionsMissingFence==0;
}

inline bool presentationTimingDrainComplete(
    PresentationTimingDrainMode mode,
    uint64_t expectedRequests,
    uint64_t returnedRecords,
    uint64_t quietMilliseconds,
    uint64_t quietWindowMilliseconds) {
 if(mode==PresentationTimingDrainMode::Fifo)
  return returnedRecords>=expectedRequests;
 return quietMilliseconds>=quietWindowMilliseconds;
}

inline bool presentationTimingDrainShouldContinue(
    PresentationTimingDrainMode mode,
    uint64_t expectedRequests,
    uint64_t returnedRecords,
    uint64_t quietMilliseconds,
    uint64_t quietWindowMilliseconds,
    uint64_t elapsedMilliseconds,
    uint64_t maximumMilliseconds) {
 if(elapsedMilliseconds>=maximumMilliseconds)return false;
 return !presentationTimingDrainComplete(
     mode,expectedRequests,returnedRecords,quietMilliseconds,
     quietWindowMilliseconds);
}

} // namespace peanuts::presentation
