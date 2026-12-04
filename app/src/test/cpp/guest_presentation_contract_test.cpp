#include "guest_presentation_contract.h"
#include <cassert>
#include <iostream>
using namespace peanuts::presentation;

int main() {
    GuestPresentationProfile guest{1280, 720, 30, 1, false, true};
    HostPresentationProfile host{2400, 1080, 120};
    auto report = validatePresentationContract(guest, host);
    assert(report.valid);
    assert(report.guestExtentPreserved && report.guestCadencePreserved);
    assert(report.hostOutputIndependent);
    assert(report.refreshesPerGuestFrameNumerator == 4);
    assert(report.refreshesPerGuestFrameDenominator == 1);
    assert(guest.renderWidth == 1280 && guest.renderHeight == 720);
    assert(guest.targetFpsNumerator == 30);

    guest.targetFpsNumerator = 60;
    report = validatePresentationContract(guest, host);
    assert(report.valid);
    assert(report.refreshesPerGuestFrameNumerator == 2);
    assert(report.refreshesPerGuestFrameDenominator == 1);

    // Non-integer cadence ratios remain rational; they are not rounded or
    // converted into a forced guest FPS.
    guest.targetFpsNumerator = 50;
    report = validatePresentationContract(guest, host);
    assert(report.valid);
    assert(report.refreshesPerGuestFrameNumerator == 12);
    assert(report.refreshesPerGuestFrameDenominator == 5);

    // Changing Android surface dimensions must not mutate guest render size.
    host.swapchainWidth = 1080;
    host.swapchainHeight = 2400;
    report = validatePresentationContract(guest, host);
    assert(report.valid);
    assert(guest.renderWidth == 1280 && guest.renderHeight == 720);

    guest.renderWidth = 0;
    assert(!validatePresentationContract(guest, host).valid);
    guest.renderWidth = 1280;
    guest.targetFpsDenominator = 0;
    assert(!validatePresentationContract(guest, host).valid);

    std::cout << "Guest presentation contract tests: PASS\n";
}
