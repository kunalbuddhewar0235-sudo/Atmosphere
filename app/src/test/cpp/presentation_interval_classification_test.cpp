#include "presentation_interval_classification.h"

#include <cassert>
#include <cmath>
#include <iostream>
#include <limits>
#include <vector>

int main() {
    const std::vector<double> intervals{
        16.6, 25.0, 33.2, 30.0, 45.0, 66.4, 0.0,
        std::numeric_limits<double>::quiet_NaN(),
        std::numeric_limits<double>::infinity()
    };
    const auto result =
        peanuts::presentation::classifyPresentationIntervals(intervals, 16.6);

    assert(result.over_1_5_refresh_cycles == 5);
    assert(result.between_1_5_and_2_5_refresh_cycles == 3);
    assert(result.over_2_5_refresh_cycles == 2);
    assert(result.over_3_5_refresh_cycles == 1);

    const auto unavailable =
        peanuts::presentation::classifyPresentationIntervals(intervals, 0.0);
    assert(unavailable.over_1_5_refresh_cycles == 0);
    assert(unavailable.between_1_5_and_2_5_refresh_cycles == 0);
    assert(unavailable.over_2_5_refresh_cycles == 0);
    assert(unavailable.over_3_5_refresh_cycles == 0);

    std::cout << "Presentation interval classification tests: PASS\n";
    return 0;
}
