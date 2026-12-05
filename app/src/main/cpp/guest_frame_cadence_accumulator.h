#pragma once

#include <cstdint>

namespace peanuts::presentation {

// Rational cadence bridge between a guest-owned frame rate and host vsync.
// The guest rate is never rounded to the host refresh rate. Call onHostVsync()
// once per observed host refresh. The return value is the number of guest
// frame deadlines that elapsed during that host interval (normally 0 or 1).
//
// This is a deterministic scheduling primitive only. It does not execute guest
// CPU work, submit Vulkan commands, or decide that a guest frame is complete.
class GuestFrameCadenceAccumulator {
public:
    bool configure(uint32_t guestFpsNumerator,
                   uint32_t guestFpsDenominator,
                   uint32_t hostRefreshMilliHz) {
        reset();
        if (guestFpsNumerator == 0 || guestFpsDenominator == 0 ||
            hostRefreshMilliHz == 0) {
            return false;
        }
        guestFpsNumerator_ = guestFpsNumerator;
        guestFpsDenominator_ = guestFpsDenominator;
        hostRefreshMilliHz_ = hostRefreshMilliHz;
        configured_ = true;
        return true;
    }

    // Returns 0 when no guest frame deadline has elapsed, 1 for the usual
    // single deadline, or >1 when the guest target exceeds host refresh.
    // A caller with >1 due should retain the newest completed frame for
    // presentation; it must not silently change the guest's simulation rate.
    uint64_t onHostVsync() {
        if (!configured_) return 0;

        // Use a wide intermediate so a valid uint32 rational profile cannot
        // overflow when the accumulator is close to its threshold.
        using Wide = unsigned __int128;
        const Wide increment = static_cast<Wide>(guestFpsNumerator_) * 1000u;
        const Wide threshold =
            static_cast<Wide>(hostRefreshMilliHz_) * guestFpsDenominator_;
        accumulator_ += increment;
        const Wide due = accumulator_ / threshold;
        accumulator_ %= threshold;
        return static_cast<uint64_t>(due);
    }

    void reset() {
        guestFpsNumerator_ = 0;
        guestFpsDenominator_ = 0;
        hostRefreshMilliHz_ = 0;
        accumulator_ = 0;
        configured_ = false;
    }

    bool configured() const { return configured_; }

private:
    uint32_t guestFpsNumerator_ = 0;
    uint32_t guestFpsDenominator_ = 0;
    uint32_t hostRefreshMilliHz_ = 0;
    unsigned __int128 accumulator_ = 0;
    bool configured_ = false;
};

} // namespace peanuts::presentation
