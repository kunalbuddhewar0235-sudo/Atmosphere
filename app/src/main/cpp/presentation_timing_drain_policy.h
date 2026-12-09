#pragma once
#include <cstdint>

namespace peanuts::presentation {

enum class PresentationTimingDrainMode {
 Fifo,
 Mailbox
};

inline bool presentationRetirementEventComplete(
    bool timingDrainComplete,
    bool presentWaitSupported,
    bool presentWaitAttempted,
    bool presentWaitCompleted) {
 if(!timingDrainComplete)return false;
 return !presentWaitSupported||(presentWaitAttempted&&presentWaitCompleted);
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
