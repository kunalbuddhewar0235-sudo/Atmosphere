#pragma once
#include <cstdint>

namespace peanuts::presentation {

enum class PresentationTimingDrainMode {
 Fifo,
 Mailbox
};

inline bool presentationTimingDrainShouldContinue(
    PresentationTimingDrainMode mode,
    uint64_t expectedRequests,
    uint64_t returnedRecords,
    uint64_t quietMilliseconds,
    uint64_t quietWindowMilliseconds,
    uint64_t elapsedMilliseconds,
    uint64_t maximumMilliseconds) {
 if(elapsedMilliseconds>=maximumMilliseconds)return false;
 if(mode==PresentationTimingDrainMode::Fifo)
  return returnedRecords<expectedRequests;
 return quietMilliseconds<quietWindowMilliseconds;
}

} // namespace peanuts::presentation
