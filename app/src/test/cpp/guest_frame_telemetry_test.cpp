#include "guest_frame_telemetry.h"
#include <cassert>
#include <chrono>
#include <cmath>

using peanuts::runtime::GuestFrameTelemetry;
using peanuts::runtime::GuestRenderProfile;

int main() {
    using Clock = GuestFrameTelemetry::Clock;
    const auto zero = Clock::time_point{};
    GuestFrameTelemetry telemetry(3);
    GuestRenderProfile guest{1280, 720, 30, 1, false};

    assert(!telemetry.beginFrame({}, zero));
    assert(telemetry.beginFrame(guest, zero));
    assert(!telemetry.beginFrame(guest, zero));
    assert(telemetry.recordCpuSubmit(3.0));
    assert(telemetry.recordGpuExecution(8.0));
    assert(telemetry.endFrame(zero + std::chrono::milliseconds(5)));

    // The first frame establishes the clock origin; the second produces
    // the first start-to-start guest interval sample.
    assert(telemetry.beginFrame(guest, zero + std::chrono::milliseconds(33)));
    assert(telemetry.recordCpuSubmit(4.0));
    assert(telemetry.recordGpuExecution(9.0));
    assert(telemetry.endFrame(zero + std::chrono::milliseconds(38)));

    auto report = telemetry.snapshot();
    assert(report.profileValid);
    assert(report.renderWidth == 1280 && report.renderHeight == 720);
    assert(report.targetFpsNumerator == 30);
    assert(report.guestFrameBudgetMs > 33.3 && report.guestFrameBudgetMs < 33.4);
    assert(report.frameSamples == 1);
    assert(report.cpuSubmitSamples == 1 && report.gpuExecutionSamples == 1);
    assert(std::abs(report.frameIntervalP50Ms - 33.0) < 0.001);
    assert(std::abs(report.cpuSubmitP95Ms - 4.0) < 0.001);
    assert(std::abs(report.gpuExecutionP95Ms - 9.0) < 0.001);

    // Guest cadence and dimensions are not overwritten by a 120 Hz host.
    GuestRenderProfile guest60{1920, 1080, 60, 1, true};
    assert(telemetry.beginFrame(guest60, zero + std::chrono::milliseconds(50)));
    assert(telemetry.recordCpuSubmit(2.0));
    assert(telemetry.recordGpuExecution(5.0));
    assert(telemetry.endFrame(zero + std::chrono::milliseconds(55)));
    report = telemetry.snapshot();
    assert(report.renderWidth == 1920 && report.renderHeight == 1080);
    assert(report.targetFpsNumerator == 60);
    assert(report.dynamicResolutionSupported);
    assert(report.frameSamples == 2);

    // Bounded history evicts oldest samples.
    assert(telemetry.beginFrame(guest60, zero + std::chrono::milliseconds(67)));
    assert(telemetry.endFrame(zero + std::chrono::milliseconds(72)));
    assert(telemetry.beginFrame(guest60, zero + std::chrono::milliseconds(84)));
    assert(telemetry.endFrame(zero + std::chrono::milliseconds(89)));
    assert(telemetry.snapshot().frameSamples == 3);

    assert(!telemetry.beginFrame(guest60, zero));
    assert(!telemetry.recordCpuSubmit(-1.0));
    telemetry.reset();
    report = telemetry.snapshot();
    assert(!report.profileValid && report.frameSamples == 0);
    return 0;
}
