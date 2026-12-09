#include "presentation_timing_drain_policy.h"
#include <cassert>
#include <iostream>

using peanuts::presentation::PresentationTimingDrainMode;
using peanuts::presentation::presentationTimingDrainComplete;
using peanuts::presentation::presentationTimingDrainShouldContinue;
using peanuts::presentation::presentationRetirementEventComplete;

int main(){
 // FIFO must keep waiting while any successful present request is unreported,
 // even after a long quiet interval. A quiet window alone is not completeness.
 assert(!presentationTimingDrainComplete(
     PresentationTimingDrainMode::Fifo,100,95,500,75));
 assert(presentationTimingDrainShouldContinue(
     PresentationTimingDrainMode::Fifo,100,95,500,75,600,1000));
 assert(presentationTimingDrainComplete(
     PresentationTimingDrainMode::Fifo,100,100,0,75));
 assert(!presentationTimingDrainShouldContinue(
     PresentationTimingDrainMode::Fifo,100,100,0,75,20,1000));

 // A timed-out FIFO drain stops polling but must remain incomplete.
 assert(!presentationTimingDrainComplete(
     PresentationTimingDrainMode::Fifo,100,95,500,75));
 assert(!presentationTimingDrainShouldContinue(
     PresentationTimingDrainMode::Fifo,100,95,500,75,1000,1000));

 // MAILBOX may legitimately omit records for images that were never displayed,
 // so its drain ends after a quiet window or the hard deadline.
 assert(!presentationTimingDrainComplete(
     PresentationTimingDrainMode::Mailbox,100,95,20,75));
 assert(presentationTimingDrainShouldContinue(
     PresentationTimingDrainMode::Mailbox,100,95,20,75,20,1000));
 assert(presentationTimingDrainComplete(
     PresentationTimingDrainMode::Mailbox,100,95,75,75));
 assert(!presentationTimingDrainShouldContinue(
     PresentationTimingDrainMode::Mailbox,100,95,75,75,100,1000));
 assert(!presentationTimingDrainComplete(
     PresentationTimingDrainMode::Mailbox,100,95,20,75));
 assert(!presentationTimingDrainShouldContinue(
     PresentationTimingDrainMode::Mailbox,100,95,20,75,1000,1000));

 // Retirement is incomplete when the optional present-wait extension is enabled
 // but the final present has not been acknowledged by the presentation engine.
 assert(!presentationRetirementEventComplete(true,true,false,false));
 assert(!presentationRetirementEventComplete(true,true,true,false));
 assert(presentationRetirementEventComplete(true,true,true,true));
 // On devices without VK_KHR_present_wait, timing drain policy remains the fallback.
 assert(presentationRetirementEventComplete(true,false,false,false));
 assert(!presentationRetirementEventComplete(false,false,false,false));

 assert(presentationTimingDrainComplete(
     PresentationTimingDrainMode::Fifo,0,0,0,75));
 std::cout<<"Presentation timing drain policy tests: PASS\n";
 return 0;
}
