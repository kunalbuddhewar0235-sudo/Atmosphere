#pragma once

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <limits>
#include <mutex>
#include <unordered_map>
#include <utility>

namespace peanuts::runtime {

class GuestProcessManager;

class GuestProcessToken {
public:
    GuestProcessToken() = default;
    GuestProcessToken(const GuestProcessToken&) = delete;
    GuestProcessToken& operator=(const GuestProcessToken&) = delete;
    GuestProcessToken& operator=(GuestProcessToken&&) = delete;

    GuestProcessToken(GuestProcessToken&& other) noexcept {
        std::lock_guard<std::mutex> lock(other.tokenMutex_);
        manager_ = std::exchange(other.manager_, nullptr);
        managerInstanceId_ = std::exchange(other.managerInstanceId_, 0);
        processId_ = std::exchange(other.processId_, 0);
    }

    explicit operator bool() const {
        std::lock_guard<std::mutex> lock(tokenMutex_);
        return manager_ != nullptr && managerInstanceId_ != 0 && processId_ != 0;
    }

    uint64_t processId() const {
        std::lock_guard<std::mutex> lock(tokenMutex_);
        return processId_;
    }

private:
    friend class GuestProcessManager;
    mutable std::mutex tokenMutex_;
    const GuestProcessManager* manager_ = nullptr;
    uint64_t managerInstanceId_ = 0;
    uint64_t processId_ = 0;
};

// A manager incarnation distinguishes separate C++ lifetimes even when storage
// is reused at the same address. Lifecycle mutations require manager pointer,
// incarnation ID, and process ID to match.
class GuestProcessManager {
public:
    enum class State : uint8_t { Created, Running, Exited };

    GuestProcessManager()
        : managerInstanceId_(allocateManagerInstanceId()) {}

    GuestProcessManager(const GuestProcessManager&) = delete;
    GuestProcessManager& operator=(const GuestProcessManager&) = delete;

    bool createProcess(GuestProcessToken& outToken) {
        std::lock_guard<std::mutex> tokenLock(outToken.tokenMutex_);
        std::lock_guard<std::mutex> lock(mutex_);
        if (outToken.manager_ != nullptr || outToken.managerInstanceId_ != 0 ||
            outToken.processId_ != 0)
            return false;
        while (nextProcessId_ != 0) {
            const uint64_t candidate = nextProcessId_;
            nextProcessId_ = candidate == std::numeric_limits<uint64_t>::max()
                ? 0 : candidate + 1;
            try {
                const auto inserted = processes_.emplace(candidate, State::Created);
                if (!inserted.second) continue;
                outToken.manager_ = this;
                outToken.managerInstanceId_ = managerInstanceId_;
                outToken.processId_ = candidate;
                return true;
            } catch (...) {
                return false;
            }
        }
        return false;
    }

    bool startProcess(const GuestProcessToken& token) {
        std::lock_guard<std::mutex> tokenLock(token.tokenMutex_);
        std::lock_guard<std::mutex> lock(mutex_);
        if (!ownsToken(token)) return false;
        const auto process = processes_.find(token.processId_);
        if (process == processes_.end() || process->second != State::Created)
            return false;
        process->second = State::Running;
        return true;
    }

    bool terminateProcess(const GuestProcessToken& token) {
        std::lock_guard<std::mutex> tokenLock(token.tokenMutex_);
        std::lock_guard<std::mutex> lock(mutex_);
        if (!ownsToken(token)) return false;
        const auto process = processes_.find(token.processId_);
        if (process == processes_.end() || process->second == State::Exited)
            return false;
        process->second = State::Exited;
        return true;
    }

    bool releaseProcess(GuestProcessToken& token) {
        std::lock_guard<std::mutex> tokenLock(token.tokenMutex_);
        std::lock_guard<std::mutex> lock(mutex_);
        if (!ownsToken(token)) return false;
        const auto process = processes_.find(token.processId_);
        if (process == processes_.end() || process->second != State::Exited)
            return false;
        processes_.erase(process);
        token.manager_ = nullptr;
        token.managerInstanceId_ = 0;
        token.processId_ = 0;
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
    static uint64_t allocateManagerInstanceId() {
        uint64_t id = nextManagerInstanceId_.fetch_add(1, std::memory_order_relaxed);
        if (id == 0)
            id = nextManagerInstanceId_.fetch_add(1, std::memory_order_relaxed);
        return id;
    }

    bool ownsToken(const GuestProcessToken& token) const {
        return token.manager_ == this &&
               token.managerInstanceId_ == managerInstanceId_ &&
               token.processId_ != 0;
    }

    inline static std::atomic<uint64_t> nextManagerInstanceId_{1};
    const uint64_t managerInstanceId_;
    mutable std::mutex mutex_;
    std::unordered_map<uint64_t, State> processes_;
    uint64_t nextProcessId_ = 1;
};

} // namespace peanuts::runtime
