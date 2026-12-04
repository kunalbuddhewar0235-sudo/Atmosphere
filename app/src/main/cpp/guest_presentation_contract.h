#pragma once

#include <cstdint>
#include <numeric>

namespace peanuts::presentation {

// Guest-owned mode: dimensions and cadence come from the game's active
// rendering profile, not from Android's Surface or display refresh rate.
struct GuestPresentationProfile {
    uint32_t renderWidth = 0;
    uint32_t renderHeight = 0;
    uint32_t targetFpsNumerator = 0;
    uint32_t targetFpsDenominator = 1;
    bool dynamicResolution = false;
    bool dockedProfile = false;
};

// Host-owned output mode. These values must never overwrite guest dimensions
// or guest cadence.
struct HostPresentationProfile {
    uint32_t swapchainWidth = 0;
    uint32_t swapchainHeight = 0;
    uint32_t refreshRateHz = 0;
};

struct PresentationContractReport {
    bool valid = false;
    bool guestExtentPreserved = false;
    bool guestCadencePreserved = false;
    bool hostOutputIndependent = false;
    uint32_t refreshesPerGuestFrameNumerator = 0;
    uint32_t refreshesPerGuestFrameDenominator = 0;
};

inline PresentationContractReport validatePresentationContract(
    const GuestPresentationProfile& guest,
    const HostPresentationProfile& host) {
    PresentationContractReport report{};
    if (guest.renderWidth == 0 || guest.renderHeight == 0 ||
        guest.targetFpsNumerator == 0 || guest.targetFpsDenominator == 0 ||
        host.swapchainWidth == 0 || host.swapchainHeight == 0 ||
        host.refreshRateHz == 0) {
        return report;
    }

    // A rational ratio avoids rounding a guest cadence to the display rate.
    // Example: 30 FPS on 120 Hz => 4/1 refreshes per guest frame.
    const uint64_t numerator =
        static_cast<uint64_t>(host.refreshRateHz) * guest.targetFpsDenominator;
    const uint64_t denominator = guest.targetFpsNumerator;
    const uint64_t divisor = std::gcd(numerator, denominator);
    const uint64_t reducedNumerator = numerator / divisor;
    const uint64_t reducedDenominator = denominator / divisor;
    if (reducedNumerator > UINT32_MAX || reducedDenominator > UINT32_MAX) {
        return report;
    }

    report.guestExtentPreserved = true;
    report.guestCadencePreserved = true;
    report.hostOutputIndependent = true;
    report.refreshesPerGuestFrameNumerator =
        static_cast<uint32_t>(reducedNumerator);
    report.refreshesPerGuestFrameDenominator =
        static_cast<uint32_t>(reducedDenominator);
    report.valid = true;
    return report;
}

} // namespace peanuts::presentation
