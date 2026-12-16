#pragma once

#include <cstddef>
#include <cstdint>
#include <memory>
#include <mutex>
#include <utility>
#include <vector>

namespace peanuts::runtime {

// Transport-neutral endpoint contract. Request/reply bytes are opaque here:
// HIPC/TIPC headers, descriptor tables, domain objects and command IDs must
// be decoded by a separately verified transport/service implementation.
class GuestIpcServiceEndpoint {
public:
    virtual ~GuestIpcServiceEndpoint() = default;
    virtual bool dispatch(const uint8_t* request, size_t requestSize,
                          std::vector<uint8_t>& reply) = 0;
};

// Owns one client-side service session. It enforces process ownership,
// open/close lifecycle, serialized synchronous dispatch and transactional
// reply publication without inventing a Switch IPC wire format.
class GuestServiceSession {
public:
    enum class State : uint8_t { Created, Open, Closed };
    enum class Result : uint8_t {
        Success,
        InvalidOwner,
        InvalidService,
        InvalidState,
        InvalidRequest,
        RequestTooLarge,
        ServiceRejected,
        ReplyTooLarge,
        DispatchException,
        SessionBusy
    };

    static constexpr size_t kMaximumMessageBytes = 1024u * 1024u;

    GuestServiceSession(uint64_t ownerProcessId,
                       std::shared_ptr<GuestIpcServiceEndpoint> endpoint)
        : ownerProcessId_(ownerProcessId), endpoint_(std::move(endpoint)) {}

    GuestServiceSession(const GuestServiceSession&) = delete;
    GuestServiceSession& operator=(const GuestServiceSession&) = delete;

    Result open() {
        std::lock_guard<std::mutex> lock(stateMutex_);
        if (state_ != State::Created) return Result::InvalidState;
        if (ownerProcessId_ == 0) return Result::InvalidOwner;
        if (!endpoint_) return Result::InvalidService;
        state_ = State::Open;
        return Result::Success;
    }

    Result sendSyncRequest(const uint8_t* request, size_t requestSize,
                           std::vector<uint8_t>& reply) {
        if (requestSize != 0 && request == nullptr) return Result::InvalidRequest;
        if (requestSize > kMaximumMessageBytes) return Result::RequestTooLarge;

        // A same-thread recursive call would otherwise wait forever on the
        // non-recursive dispatch mutex. Detect it before acquiring the mutex;
        // requests on other threads still serialize normally.
        for (DispatchContext* context = currentDispatchContext_;
             context != nullptr; context = context->previous) {
            if (context->session == this) return Result::SessionBusy;
        }

        // A single session serializes synchronous requests. The endpoint is
        // called without stateMutex_ held, so endpoint callbacks cannot
        // deadlock state inspection; close is rejected while dispatch is active.
        // Top-level callers retain normal serialization. A nested cross-session
        // call must not wait on another session's dispatch lock: two threads
        // can otherwise hold A/B respectively and deadlock while calling B/A.
        std::unique_lock<std::mutex> dispatchLock(dispatchMutex_, std::defer_lock);
        if (currentDispatchContext_ != nullptr) {
            if (!dispatchLock.try_lock()) return Result::SessionBusy;
        } else {
            dispatchLock.lock();
        }
        std::shared_ptr<GuestIpcServiceEndpoint> endpoint;
        {
            std::lock_guard<std::mutex> lock(stateMutex_);
            if (state_ != State::Open) return Result::InvalidState;
            endpoint = endpoint_;
            if (!endpoint) return Result::InvalidService;
            ++inFlight_;
        }

        std::vector<uint8_t> candidateReply;
        bool dispatched = false;
        Result result = Result::Success;
        // Scope the thread-local chain so every exit path (including a
        // future early return or newly added throwing operation) restores it.
        DispatchContextScope dispatchContext(this);
        try {
            dispatched = endpoint->dispatch(request, requestSize, candidateReply);
            if (!dispatched) result = Result::ServiceRejected;
            else if (candidateReply.size() > kMaximumMessageBytes)
                result = Result::ReplyTooLarge;
        } catch (...) {
            result = Result::DispatchException;
        }

        {
            std::lock_guard<std::mutex> lock(stateMutex_);
            --inFlight_;
        }
        if (result == Result::Success) reply.swap(candidateReply);
        return result;
    }

    Result close() {
        std::lock_guard<std::mutex> lock(stateMutex_);
        if (state_ != State::Open) return Result::InvalidState;
        if (inFlight_ != 0) return Result::SessionBusy;
        endpoint_.reset();
        state_ = State::Closed;
        return Result::Success;
    }

    State state() const {
        std::lock_guard<std::mutex> lock(stateMutex_);
        return state_;
    }

    uint64_t ownerProcessId() const { return ownerProcessId_; }

private:
    struct DispatchContext {
        const GuestServiceSession* session;
        DispatchContext* previous;
    };
    inline static thread_local DispatchContext* currentDispatchContext_ = nullptr;

    class DispatchContextScope {
    public:
        explicit DispatchContextScope(const GuestServiceSession* session) noexcept
            : context_{session, currentDispatchContext_} {
            currentDispatchContext_ = &context_;
        }
        ~DispatchContextScope() noexcept {
            currentDispatchContext_ = context_.previous;
        }
        DispatchContextScope(const DispatchContextScope&) = delete;
        DispatchContextScope& operator=(const DispatchContextScope&) = delete;
    private:
        DispatchContext context_;
    };

    const uint64_t ownerProcessId_;
    mutable std::mutex stateMutex_;
    std::mutex dispatchMutex_;
    std::shared_ptr<GuestIpcServiceEndpoint> endpoint_;
    State state_ = State::Created;
    size_t inFlight_ = 0;
};

} // namespace peanuts::runtime
