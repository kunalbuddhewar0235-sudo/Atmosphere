#pragma once

#include <cstddef>
#include <cstdint>
#include <limits>
#include <mutex>
#include <unordered_map>

namespace peanuts::runtime {

// Shared identity/lifecycle registry for executors that model processes in one
// host runtime. Guest address spaces, thread tables and handle tables remain
// owned by their individual GuestProcessExecutor instances.
class GuestProcessManager {
public:
    enum class State : uint8_t { Created, Running, Exited };

    bool createProcess(uint64_t& outProcessId) {
        std::lock_guard<std::mutex> lock(mutex_);
        outProcessId = 0;
        while (nextProcessId_ != 0) {
            const uint64_t candidate = nextProcessId_;
            nextProcessId_ = candidate == std::numeric_limits<uint64_t>::max()
                ? 0 : candidate + 1;
            try {
                const auto inserted = processes_.emplace(candidate, State::Created);
                if (!inserted.second) continue;
                outProcessId = candidate;
                return true;
            } catch (...) {
                return false;
            }
        }
        return false;
    }

    bool startProcess(uint64_t processId) {
        if (processId == 0) return false;
        std::lock_guard<std::mutex> lock(mutex_);
        const auto process = processes_.find(processId);
        if (process == processes_.end() || process->second != State::Created)
            return false;
        process->second = State::Running;
        return true;
    }

    bool terminateProcess(uint64_t processId) {
        if (processId == 0) return false;
        std::lock_guard<std::mutex> lock(mutex_);
        const auto process = processes_.find(processId);
        if (process == processes_.end() || process->second == State::Exited)
            return false;
        process->second = State::Exited;
        return true;
    }

    // Called only after the executor has torn down its private synchronization
    // runtime and execution resources. Only terminal records are reclaimable:
    // Created records may still belong to an executor preparing its address
    // space, while Running records may still have live execution resources.
    bool releaseProcess(uint64_t processId) {
        if (processId == 0) return false;
        std::lock_guard<std::mutex> lock(mutex_);
        const auto process = processes_.find(processId);
        if (process == processes_.end() || process->second != State::Exited)
            return false;
        processes_.erase(process);
        return true;
    }

    bool processState(uint64_t processId, State& outState) const {
        if (processId == 0) return false;
        std::lock_guard<std::mutex> lock(mutex_);
        const auto process = processes_.find(processId);
        if (process == processes_.end()) return false;
        outState = process->second;
        return true;
    }

    size_t processCount() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return processes_.size();
    }

private:
    mutable std::mutex mutex_;
    std::unordered_map<uint64_t, State> processes_;
    // IDs are monotonically allocated and never recycled within this manager.
    uint64_t nextProcessId_ = 1;
};

} // namespace peanuts::runtime
