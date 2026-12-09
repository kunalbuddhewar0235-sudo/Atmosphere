#pragma once

#include <cmath>
#include <cstdint>
#include <vector>

namespace peanuts::presentation {

struct PresentationIntervalClassification {
    uint64_t over_1_5_refresh_cycles = 0;
    uint64_t between_1_5_and_2_5_refresh_cycles = 0;
    uint64_t over_2_5_refresh_cycles = 0;
    uint64_t over_3_5_refresh_cycles = 0;
};

inline PresentationIntervalClassification classifyPresentationIntervals(
    const std::vector<double>& intervalsMs,
    double refreshCycleMs) noexcept {
    PresentationIntervalClassification result{};
    if (!(refreshCycleMs > 0.0) || !std::isfinite(refreshCycleMs)) {
        return result;
    }

    const double oneAndHalfCycles = refreshCycleMs * 1.5;
    const double twoAndHalfCycles = refreshCycleMs * 2.5;
    const double threeAndHalfCycles = refreshCycleMs * 3.5;
    for (const double intervalMs : intervalsMs) {
        if (!(intervalMs > 0.0) || !std::isfinite(intervalMs)) {
            continue;
        }
        if (intervalMs > oneAndHalfCycles) {
            ++result.over_1_5_refresh_cycles;
        }
        if (intervalMs > oneAndHalfCycles && intervalMs <= twoAndHalfCycles) {
            ++result.between_1_5_and_2_5_refresh_cycles;
        }
        if (intervalMs > twoAndHalfCycles) {
            ++result.over_2_5_refresh_cycles;
        }
        if (intervalMs > threeAndHalfCycles) {
            ++result.over_3_5_refresh_cycles;
        }
    }
    return result;
}

} // namespace peanuts::presentation
