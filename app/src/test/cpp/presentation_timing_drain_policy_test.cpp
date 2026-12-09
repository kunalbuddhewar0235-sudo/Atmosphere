#include "presentation_timing_drain_policy.h"
#include <cassert>
#include <iostream>

using peanuts::presentation::PresentationTimingDrainMode;
using peanuts::presentation::presentationTimingDrainComplete;
using peanuts::presentation::presentationTimingDrainShouldContinue;
using peanuts::presentation::presentationRetirementEventComplete;
using peanuts::presentation::presentIdCanBeEnabled;
using peanuts::presentation::presentWaitCanBeEnabled;
using peanuts::presentation::presentIdFeatureShouldBeQueried;
using peanuts::presentation::presentWaitFeatureShouldBeQueried;
using peanuts::presentation::kRetirementTimingPollDeferralMilliseconds;
using peanuts::presentation::shutdownFenceShouldBeCounted;
using peanuts::presentation::shutdownFenceStateValidated;

int main(){
 // The native renderer's retirement poll deferral and report field share
 // one source of truth. This prevents stale UI-only metadata.
 static_assert(kRetirementTimingPollDeferralMilliseconds==50,
               "Phase 0.93C retirement poll deferral must be 50 ms");

 // Present ID's feature query must run independently from Present Wait.
 // This reproduces the exact capability combination seen on the test phone:
 // present_id advertised while present_wait is absent.
 assert(presentIdFeatureShouldBeQueried(true,true));
 assert(!presentIdFeatureShouldBeQueried(true,false));
 assert(!presentIdFeatureShouldBeQueried(false,true));
 assert(presentWaitFeatureShouldBeQueried(true,true,true));
 assert(!presentWaitFeatureShouldBeQueried(true,true,false));
 assert(!presentWaitFeatureShouldBeQueried(true,false,true));
 assert(!presentWaitFeatureShouldBeQueried(false,true,true));

 // Present ID is independently enabled when its own extension and feature
 // are available, even on drivers without VK_KHR_present_wait.
 assert(presentIdCanBeEnabled(true,true));
 assert(!presentIdCanBeEnabled(true,false));
 assert(!presentIdCanBeEnabled(false,true));
 assert(!presentIdCanBeEnabled(false,false));
 assert(!presentWaitCanBeEnabled(true,false,false));
 assert(!presentWaitCanBeEnabled(true,true,false));
 assert(!presentWaitCanBeEnabled(false,true,true));
 assert(presentWaitCanBeEnabled(true,true,true));
 // A still-running submission is expected to have an unsignalled fence
 // before device idle; it is not a teardown failure by itself.
 assert(shutdownFenceShouldBeCounted(true,true,true));
 assert(!shutdownFenceShouldBeCounted(false,true,true));
 assert(!shutdownFenceShouldBeCounted(true,false,true));
 assert(!shutdownFenceShouldBeCounted(true,true,false));

 // After a successful vkDeviceWaitIdle, every tracked submission fence must
 // be signalled. A query error or a still-unsignalled fence fails the audit.
 assert(shutdownFenceStateValidated(true,0,0,0));
 assert(!shutdownFenceStateValidated(false,0,0,0));
 assert(!shutdownFenceStateValidated(true,1,0,0));
 assert(!shutdownFenceStateValidated(true,0,1,0));
 assert(!shutdownFenceStateValidated(true,0,0,1));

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
