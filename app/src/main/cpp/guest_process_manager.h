#pragma once

#include <cstddef>
#include <cstdint>
#include <limits>
#include <mutex>
#include <unordered_map>
#include <utility>

namespace peanuts::runtime {

class GuestProcessManager;

// Move-only authority for one process record. A token is issued only by its
// manager and cannot be forged from a numeric PID. Keep it in the owning
// executor; do not expose it to guest code or unrelated host components.
//
// The token has its own mutex because callers can accidentally race two
// different managers using the same output token. Manager operations always
// lock token first, then manager, giving every such operation one lock order.
class GuestProcessToken {
public:
    GuestProcessToken() = default;
    GuestProcessToken(const GuestProcessToken&) = delete;
    GuestProcessToken& operator=(const GuestProcessToken&) = delete;
    GuestProcessToken& operator=(GuestProcessToken&&) = delete;

    GuestProcessToken(GuestProcessToken&& other) noexcept {
        std::lock_guard<std::mutex> lock(other.tokenMutex_);
        manager_ = std::exchange(other.manager_, nullptr);
        processId_ = std::exchange(other.processId_, 0);
    }

    explicit operator bool() const {
        std::lock_guard<std::mutex> lock(tokenMutex_);
        return manager_ != nullptr && processId_ != 0;
    }

    uint64_t processId() const {
        std::lock_guard<std::mutex> lock(tokenMutex_);
        return processId_;
    }

private:
    friend class GuestProcessManager;
    mutable std::mutex tokenMutex_;
    const GuestProcessManager* manager_ = nullptr;
    uint64_t processId_ = 0;
};

// Shared identity/lifecycle registry for executors that model processes in one
// host runtime. Guest address spaces, thread tables and handle tables remain
// owned by individual GuestProcessExecutor instances.
//
// Mutations require the move-only token issued for that exact process. Knowing
// a numeric PID is enough to query diagnostics, never enough to start,
// terminate, or reclaim another executor's process.
class GuestProcessManager {
public:
    enum class State : uint8_t { Created, Running, Exited };

    bool createProcess(GuestProcessToken& outToken) {
        // Lock order is always token -> manager, including when the same token
        // is mistakenly passed to two unrelated manager instances concurrently.
        std::lock_guard<std::mutex> tokenLock(outToken.tokenMutex_);
        std::lock_guard<std::mutex> lock(mutex_);
        if (outToken.manager_ != nullptr || outToken.processId_ != 0)
            return false;
        while (nextProcessId_ != 0) {
            const uint64_t candidate = nextProcessId_;
            nextProcessId_ = candidate == std::numeric_limits<uint64_t>::max()
                ? 0 : candidate + 1;
            try {
                const auto inserted = processes_.emplace(candidate, State::Created);
                if (!inserted.second) continue;
                outToken.manager_ = this;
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

    // Reclamation is terminal-only and requires the exact owner's token.
    // Running records may still have execution resources; Created records may
    // still be bound to an executor that is preparing to start.
    bool releaseProcess(GuestProcessToken& token) {
        std::lock_guard<std::mutex> tokenLock(token.tokenMutex_);
        std::lock_guard<std::mutex> lock(mutex_);
        if (!ownsToken(token)) return false;
        const auto process = processes_.find(token.processId_);
        if (process == processes_.end() || process->second != State::Exited)
            return false;
        processes_.erase(process);
        token.manager_ = nullptr;
        token.processId_ = 0;
        return true;
    }

    // Read-only diagnostics intentionally accept a numeric ID. Mutating
    // lifecycle transitions always require GuestProcessToken.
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
    bool ownsToken(const GuestProcessToken& token) const {
        return token.manager_ == this && token.processId_ != 0;
    }

    mutable std::mutex mutex_;
    std::unordered_map<uint64_t, State> processes_;
    // IDs are monotonically allocated and never recycled within this manager.
    uint64_t nextProcessId_ = 1;
};

} // namespace peanuts::runtime
