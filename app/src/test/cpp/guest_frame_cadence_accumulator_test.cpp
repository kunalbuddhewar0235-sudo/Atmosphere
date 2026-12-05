#include "guest_frame_cadence_accumulator.h"

#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>

using peanuts::presentation::GuestFrameCadenceAccumulator;

static uint64_t countDeadlines(GuestFrameCadenceAccumulator& pacer,
                               uint32_t hostVsyncs) {
    uint64_t total = 0;
    for (uint32_t i = 0; i < hostVsyncs; ++i)
        total += pacer.onHostVsync();
    return total;
}

int main() {
    GuestFrameCadenceAccumulator pacer;

    // 30 FPS guest on 120 Hz host: exactly one guest deadline per 4 refreshes.
    assert(pacer.configure(30, 1, 120000));
    std::vector<uint32_t> intervals;
    uint32_t sinceLast = 0;
    for (uint32_t i = 0; i < 120; ++i) {
        ++sinceLast;
        if (pacer.onHostVsync() == 1) {
            intervals.push_back(sinceLast);
            sinceLast = 0;
        }
    }
    assert(intervals.size() == 30);
    for (uint32_t interval : intervals) assert(interval == 4);

    // 60 FPS guest on 120 Hz host: one deadline every two refreshes.
    assert(pacer.configure(60, 1, 120000));
    assert(countDeadlines(pacer, 120) == 60);

    // 60 FPS guest on 60 Hz host: one deadline on every refresh.
    assert(pacer.configure(60, 1, 60000));
    assert(countDeadlines(pacer, 120) == 120);

    // 50 FPS guest on 60 Hz host: preserve the fractional cadence exactly;
    // the interval pattern uses 1- and 2-refresh gaps, totalling 50 frames.
    assert(pacer.configure(50, 1, 60000));
    intervals.clear();
    sinceLast = 0;
    for (uint32_t i = 0; i < 60; ++i) {
        ++sinceLast;
        if (pacer.onHostVsync() == 1) {
            intervals.push_back(sinceLast);
            sinceLast = 0;
        }
    }
    assert(intervals.size() == 50);
    for (uint32_t interval : intervals)
        assert(interval == 1 || interval == 2);

    // Preserve rational rates such as 30000/1001 FPS without integer rounding.
    assert(pacer.configure(30000, 1001, 120000));
    assert(countDeadlines(pacer, 120000) == 29970);

    // 60 FPS on a 59.94 Hz display is faster than host refresh; report elapsed
    // guest deadlines without overflowing or pretending the display is 60 Hz.
    assert(pacer.configure(60, 1, 59940));
    assert(countDeadlines(pacer, 999) == 1000);

    assert(!pacer.configure(0, 1, 120000));
    assert(!pacer.configured());
    assert(pacer.onHostVsync() == 0);
    assert(!pacer.configure(60, 0, 120000));
    assert(!pacer.configure(60, 1, 0));

    std::cout << "Guest frame cadence accumulator tests: PASS\n";
}
