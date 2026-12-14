#pragma once

#include "guest_service_session.h"

#include <cstddef>
#include <cstdint>
#include <memory>
#include <mutex>
#include <new>
#include <unordered_map>
#include <utility>

namespace peanuts::runtime {

// Process-scoped capability table for transport-neutral service sessions.
// Handles advance monotonically and are never reused within one process
// lifetime. Exhaustion fails closed rather than wrapping to an old capability.
class GuestServiceSessionTable {
public:
    using Handle = uint32_t;
    enum class Result : uint8_t {
        Success, InvalidOwner, InvalidService, InvalidHandle, InvalidState,
        SessionBusy, OutOfHandles, OutOfResource,
    };
    static constexpr size_t kMaximumSessions = 1024;

    bool bindProcess(uint64_t ownerProcessId) {
        std::lock_guard<std::mutex> lock(mutex_);
        if (ownerProcessId == 0 || ownerProcessId_ != 0 || !sessions_.empty())
            return false;
        ownerProcessId_ = ownerProcessId;
        nextHandle_ = 1;
        return true;
    }

    Result open(uint64_t ownerProcessId,
                std::shared_ptr<GuestIpcServiceEndpoint> endpoint,
                Handle& outHandle) {
        outHandle = 0;
        if (!endpoint) return Result::InvalidService;
        std::lock_guard<std::mutex> lock(mutex_);
        if (ownerProcessId == 0 || ownerProcessId != ownerProcessId_)
            return Result::InvalidOwner;
        if (sessions_.size() >= kMaximumSessions || nextHandle_ == 0)
            return Result::OutOfHandles;
        try {
            auto session = std::make_shared<GuestServiceSession>(
                ownerProcessId_, std::move(endpoint));
            if (session->open() != GuestServiceSession::Result::Success)
                return Result::InvalidState;
            for (size_t attempt = 0; attempt < kMaximumSessions; ++attempt) {
                if (nextHandle_ == 0) return Result::OutOfHandles;
                const Handle candidate = nextHandle_++;
                if (sessions_.find(candidate) != sessions_.end()) continue;
                const auto inserted = sessions_.emplace(candidate, session);
                if (!inserted.second) continue;
                outHandle = candidate;
                return Result::Success;
            }
            return Result::OutOfHandles;
        } catch (const std::bad_alloc&) {
            return Result::OutOfResource;
        }
    }

    std::shared_ptr<GuestServiceSession> lookup(
        uint64_t ownerProcessId, Handle handle) const {
        if (ownerProcessId == 0 || handle == 0) return {};
        std::lock_guard<std::mutex> lock(mutex_);
        if (ownerProcessId != ownerProcessId_) return {};
        const auto it = sessions_.find(handle);
        return it == sessions_.end()
            ? std::shared_ptr<GuestServiceSession>{} : it->second;
    }

    Result close(uint64_t ownerProcessId, Handle handle) {
        std::lock_guard<std::mutex> lock(mutex_);
        if (ownerProcessId == 0 || ownerProcessId != ownerProcessId_)
            return Result::InvalidOwner;
        const auto it = sessions_.find(handle);
        if (handle == 0 || it == sessions_.end()) return Result::InvalidHandle;
        const auto result = it->second->close();
        if (result == GuestServiceSession::Result::SessionBusy)
            return Result::SessionBusy;
        if (result != GuestServiceSession::Result::Success)
            return Result::InvalidState;
        sessions_.erase(it);
        return Result::Success;
    }

    size_t count(uint64_t ownerProcessId) const {
        std::lock_guard<std::mutex> lock(mutex_);
        return ownerProcessId != 0 && ownerProcessId == ownerProcessId_
            ? sessions_.size() : 0;
    }

    void reset(uint64_t ownerProcessId) noexcept {
        std::lock_guard<std::mutex> lock(mutex_);
        if (ownerProcessId_ != 0 && ownerProcessId != ownerProcessId_) return;
        sessions_.clear();
        ownerProcessId_ = 0;
        nextHandle_ = 1;
    }

private:
    mutable std::mutex mutex_;
    uint64_t ownerProcessId_ = 0;
    Handle nextHandle_ = 1;
    std::unordered_map<Handle, std::shared_ptr<GuestServiceSession>> sessions_;
};

} // namespace peanuts::runtime
