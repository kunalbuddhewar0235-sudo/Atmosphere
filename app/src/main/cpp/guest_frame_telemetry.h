#pragma once

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <optional>
#include <vector>

namespace peanuts::runtime {

// Measurements supplied by the guest scheduler/renderer. These are not
// inferred from Android Surface refresh or host swapchain dimensions.
struct GuestRenderProfile {
    uint32_t renderWidth = 0;
    uint32_t renderHeight = 0;
    uint32_t targetFpsNumerator = 0;
    uint32_t targetFpsDenominator = 1;
    bool dynamicResolutionSupported = false;

    bool valid() const {
        return renderWidth > 0 && renderHeight > 0 &&
               targetFpsNumerator > 0 && targetFpsDenominator > 0;
    }

    double frameBudgetMs() const {
        return valid()
            ? 1000.0 * static_cast<double>(targetFpsDenominator) /
                  static_cast<double>(targetFpsNumerator)
            : 0.0;
    }
};

struct GuestFrameSample {
    double frameIntervalMs = 0.0;
    std::optional<double> cpuSubmitMs;
    std::optional<double> gpuExecutionMs;
};

struct GuestFrameTelemetrySnapshot {
    bool profileValid = false;
    uint32_t renderWidth = 0;
    uint32_t renderHeight = 0;
    uint32_t targetFpsNumerator = 0;
    uint32_t targetFpsDenominator = 1;
    bool dynamicResolutionSupported = false;
    double guestFrameBudgetMs = 0.0;
    size_t frameSamples = 0;
    size_t cpuSubmitSamples = 0;
    size_t gpuExecutionSamples = 0;
    double frameIntervalP50Ms = 0.0;
    double frameIntervalP95Ms = 0.0;
    double cpuSubmitP95Ms = 0.0;
    double gpuExecutionP95Ms = 0.0;
};

// Bounded, caller-serialized telemetry collector. The guest execution loop
// must explicitly mark frame boundaries and timing scopes. No host refresh,
// Android surface size, or guessed guest cadence enters this collector.
class GuestFrameTelemetry {
public:
    using Clock = std::chrono::steady_clock;
    using TimePoint = Clock::time_point;

    explicit GuestFrameTelemetry(size_t capacity = 120)
        : capacity_(capacity == 0 ? 1 : capacity) {}

    bool beginFrame(const GuestRenderProfile& profile, TimePoint now) {
        if (frameOpen_ || !profile.valid() ||
            (previousFrameStart_ && now <= *previousFrameStart_)) return false;
        profile_ = profile;
        frameStart_ = now;
        frameOpen_ = true;
        currentCpuSubmitMs_.reset();
        currentGpuExecutionMs_.reset();
        return true;
    }

    bool recordCpuSubmit(double milliseconds) {
        if (!frameOpen_ || !validDuration(milliseconds)) return false;
        currentCpuSubmitMs_ = milliseconds;
        return true;
    }

    bool recordGpuExecution(double milliseconds) {
        if (!frameOpen_ || !validDuration(milliseconds)) return false;
        currentGpuExecutionMs_ = milliseconds;
        return true;
    }

    bool endFrame(TimePoint now) {
        if (!frameOpen_ || now < frameStart_) return false;
        if (previousFrameStart_) {
            const double interval =
                std::chrono::duration<double, std::milli>(
                    frameStart_ - *previousFrameStart_).count();
            if (validDuration(interval)) {
                GuestFrameSample sample{};
                sample.frameIntervalMs = interval;
                sample.cpuSubmitMs = currentCpuSubmitMs_;
                sample.gpuExecutionMs = currentGpuExecutionMs_;
                samples_.push_back(sample);
                while (samples_.size() > capacity_) samples_.pop_front();
            }
        }
        previousFrameStart_ = frameStart_;
        frameOpen_ = false;
        return true;
    }

    void reset() {
        samples_.clear();
        previousFrameStart_.reset();
        currentCpuSubmitMs_.reset();
        currentGpuExecutionMs_.reset();
        frameOpen_ = false;
        profile_ = {};
    }

    GuestFrameTelemetrySnapshot snapshot() const {
        GuestFrameTelemetrySnapshot out{};
        out.profileValid = profile_.valid();
        out.renderWidth = profile_.renderWidth;
        out.renderHeight = profile_.renderHeight;
        out.targetFpsNumerator = profile_.targetFpsNumerator;
        out.targetFpsDenominator = profile_.targetFpsDenominator;
        out.dynamicResolutionSupported = profile_.dynamicResolutionSupported;
        out.guestFrameBudgetMs = profile_.frameBudgetMs();
        out.frameSamples = samples_.size();

        std::vector<double> intervals;
        std::vector<double> cpu;
        std::vector<double> gpu;
        intervals.reserve(samples_.size());
        for (const auto& sample : samples_) {
            intervals.push_back(sample.frameIntervalMs);
            if (sample.cpuSubmitMs) cpu.push_back(*sample.cpuSubmitMs);
            if (sample.gpuExecutionMs) gpu.push_back(*sample.gpuExecutionMs);
        }
        out.cpuSubmitSamples = cpu.size();
        out.gpuExecutionSamples = gpu.size();
        out.frameIntervalP50Ms = percentile(intervals, 0.50);
        out.frameIntervalP95Ms = percentile(intervals, 0.95);
        out.cpuSubmitP95Ms = percentile(cpu, 0.95);
        out.gpuExecutionP95Ms = percentile(gpu, 0.95);
        return out;
    }

private:
    static bool validDuration(double value) {
        return std::isfinite(value) && value >= 0.0;
    }

    static double percentile(std::vector<double>& values, double fraction) {
        if (values.empty()) return 0.0;
        std::sort(values.begin(), values.end());
        const size_t index = static_cast<size_t>(
            std::ceil(fraction * static_cast<double>(values.size()))) - 1;
        return values[std::min(index, values.size() - 1)];
    }

    size_t capacity_;
    GuestRenderProfile profile_{};
    std::deque<GuestFrameSample> samples_;
    std::optional<TimePoint> previousFrameStart_;
    TimePoint frameStart_{};
    std::optional<double> currentCpuSubmitMs_;
    std::optional<double> currentGpuExecutionMs_;
    bool frameOpen_ = false;
};

} // namespace peanuts::runtime
