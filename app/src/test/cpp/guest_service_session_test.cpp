#include "guest_service_session.h"

#include <cassert>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <thread>
#include <vector>

namespace {
class EchoEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    bool dispatch(const uint8_t* request, size_t requestSize,
                  std::vector<uint8_t>& reply) override {
        ++calls;
        if (throwOnDispatch) throw std::runtime_error("fixture dispatch exception");
        if (reject) {
            reply = {0xEE};
            return false;
        }
        reply.clear();
        if (requestSize != 0) reply.assign(request, request + requestSize);
        reply.push_back(0xA5);
        return true;
    }
    size_t calls = 0;
    bool reject = false;
    bool throwOnDispatch = false;
};

class BlockingSerializedEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    bool dispatch(const uint8_t* request, size_t requestSize,
                  std::vector<uint8_t>& reply) override {
        std::unique_lock<std::mutex> lock(mutex_);
        ++active_;
        ++calls_;
        if (active_ > maximumActive_) maximumActive_ = active_;
        condition_.notify_all();
        condition_.wait(lock, [&] { return released_; });
        reply.clear();
        if (requestSize != 0) reply.assign(request, request + requestSize);
        reply.push_back(0x5A);
        --active_;
        condition_.notify_all();
        return true;
    }

    void waitForCalls(size_t count) {
        std::unique_lock<std::mutex> lock(mutex_);
        condition_.wait(lock, [&] { return calls_ >= count; });
    }

    void release() {
        std::lock_guard<std::mutex> lock(mutex_);
        released_ = true;
        condition_.notify_all();
    }

    size_t calls() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return calls_;
    }

    size_t maximumActive() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return maximumActive_;
    }

private:
    mutable std::mutex mutex_;
    std::condition_variable condition_;
    size_t calls_ = 0;
    size_t active_ = 0;
    size_t maximumActive_ = 0;
    bool released_ = false;
};

class ReentrantEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    peanuts::runtime::GuestServiceSession* session = nullptr;
    peanuts::runtime::GuestServiceSession::Result nestedResult =
        peanuts::runtime::GuestServiceSession::Result::InvalidState;

    bool dispatch(const uint8_t*, size_t,
                  std::vector<uint8_t>& reply) override {
        const uint8_t nestedRequest = 0x7F;
        std::vector<uint8_t> nestedReply;
        nestedResult = session->sendSyncRequest(
            &nestedRequest, sizeof(nestedRequest), nestedReply);
        reply = {0x5A};
        return true;
    }
};

class NestedSessionEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    peanuts::runtime::GuestServiceSession* nestedSession = nullptr;
    peanuts::runtime::GuestServiceSession::Result nestedResult =
        peanuts::runtime::GuestServiceSession::Result::InvalidState;
    bool throwAfterNestedDispatch = false;

    bool dispatch(const uint8_t*, size_t,
                  std::vector<uint8_t>& reply) override {
        const uint8_t nestedRequest = 0x31;
        std::vector<uint8_t> nestedReply;
        nestedResult = nestedSession->sendSyncRequest(
            &nestedRequest, sizeof(nestedRequest), nestedReply);
        if (throwAfterNestedDispatch)
            throw std::runtime_error("fixture exception after nested dispatch");
        reply = {0x6B};
        return true;
    }
};

class OversizedReplyEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    bool dispatch(const uint8_t*, size_t,
                  std::vector<uint8_t>& reply) override {
        reply.assign(peanuts::runtime::GuestServiceSession::kMaximumMessageBytes + 1u, 0);
        return true;
    }
};
class CrossThreadCycleGate {
public:
    void waitForBothDispatches() {
        std::unique_lock<std::mutex> lock(mutex_);
        ++entered_;
        condition_.notify_all();
        condition_.wait(lock, [&] { return entered_ >= 2; });
    }

    // Keep both outer dispatches alive until both nested attempts have
    // completed. Otherwise the first worker could return from its endpoint
    // and release its dispatch mutex before the second worker tries it.
    void waitForBothNestedCalls() {
        std::unique_lock<std::mutex> lock(mutex_);
        ++nestedCalls_;
        condition_.notify_all();
        condition_.wait(lock, [&] { return nestedCalls_ >= 2; });
    }
private:
    std::mutex mutex_;
    std::condition_variable condition_;
    size_t entered_ = 0;
    size_t nestedCalls_ = 0;
};

class CrossThreadCycleEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    std::shared_ptr<CrossThreadCycleGate> gate;
    peanuts::runtime::GuestServiceSession* target = nullptr;
    peanuts::runtime::GuestServiceSession::Result nestedResult =
        peanuts::runtime::GuestServiceSession::Result::InvalidState;
    uint8_t replyByte = 0;
    bool dispatch(const uint8_t*, size_t, std::vector<uint8_t>& reply) override {
        gate->waitForBothDispatches();
        const uint8_t nestedRequest = 0x62;
        std::vector<uint8_t> nestedReply;
        nestedResult = target->sendSyncRequest(&nestedRequest, sizeof(nestedRequest), nestedReply);
        gate->waitForBothNestedCalls();
        reply = {replyByte};
        return true;
    }
};

}

int main() {
    using Session = peanuts::runtime::GuestServiceSession;
    using Result = Session::Result;
    using State = Session::State;

    auto endpoint = std::make_shared<EchoEndpoint>();
    Session session(42, endpoint);
    assert(session.ownerProcessId() == 42);
    assert(session.state() == State::Created);
    std::vector<uint8_t> reply{0x11, 0x22};
    const uint8_t request[] = {0x10, 0x20, 0x30};

    assert(session.sendSyncRequest(request, sizeof(request), reply) ==
           Result::InvalidState);
    assert((reply == std::vector<uint8_t>{0x11, 0x22}));
    assert(session.open() == Result::Success);
    assert(session.state() == State::Open);
    assert(session.open() == Result::InvalidState);

    assert(session.sendSyncRequest(nullptr, 1, reply) == Result::InvalidRequest);
    assert(session.sendSyncRequest(request, Session::kMaximumMessageBytes + 1u,
                                   reply) == Result::RequestTooLarge);
    assert((reply == std::vector<uint8_t>{0x11, 0x22}));

    assert(session.sendSyncRequest(request, sizeof(request), reply) == Result::Success);
    assert((reply == std::vector<uint8_t>{0x10, 0x20, 0x30, 0xA5}));
    assert(endpoint->calls == 1);
    assert(session.sendSyncRequest(nullptr, 0, reply) == Result::Success);
    assert((reply == std::vector<uint8_t>{0xA5}));

    endpoint->reject = true;
    reply = {0x44};
    assert(session.sendSyncRequest(request, sizeof(request), reply) ==
           Result::ServiceRejected);
    assert((reply == std::vector<uint8_t>{0x44}));
    endpoint->reject = false;

    endpoint->throwOnDispatch = true;
    assert(session.sendSyncRequest(request, sizeof(request), reply) ==
           Result::DispatchException);
    assert((reply == std::vector<uint8_t>{0x44}));
    endpoint->throwOnDispatch = false;

    Session oversized(43, std::make_shared<OversizedReplyEndpoint>());
    assert(oversized.open() == Result::Success);
    assert(oversized.sendSyncRequest(request, sizeof(request), reply) ==
           Result::ReplyTooLarge);
    assert((reply == std::vector<uint8_t>{0x44}));

    Session invalidOwner(0, endpoint);
    assert(invalidOwner.open() == Result::InvalidOwner);
    Session invalidEndpoint(44, nullptr);
    assert(invalidEndpoint.open() == Result::InvalidService);

    // Concurrent callers on one session are serialized at the transport
    // boundary. The second request cannot enter the endpoint while the first
    // is blocked, and both replies are published independently after release.
    auto serializedEndpoint = std::make_shared<BlockingSerializedEndpoint>();
    Session serialized(45, serializedEndpoint);
    assert(serialized.open() == Result::Success);
    std::vector<uint8_t> firstReply{0xA0};
    std::vector<uint8_t> secondReply{0xB0};
    bool firstRequestSucceeded = false;
    bool secondRequestSucceeded = false;
    std::thread firstWorker([&] {
        const uint8_t firstRequest[] = {0x11};
        firstRequestSucceeded = serialized.sendSyncRequest(
            firstRequest, sizeof(firstRequest), firstReply) == Result::Success;
    });
    serializedEndpoint->waitForCalls(1);

    // Closing an open session while an endpoint dispatch is in flight must
    // fail without detaching the endpoint or transitioning the session.
    assert(serialized.close() == Result::SessionBusy);
    assert(serialized.state() == State::Open);

    std::atomic<bool> secondWorkerStarted{false};
    std::thread secondWorker([&] {
        const uint8_t secondRequest[] = {0x22};
        secondWorkerStarted.store(true, std::memory_order_release);
        secondRequestSucceeded = serialized.sendSyncRequest(
            secondRequest, sizeof(secondRequest), secondReply) == Result::Success;
    });
    while (!secondWorkerStarted.load(std::memory_order_acquire))
        std::this_thread::yield();
    std::this_thread::sleep_for(std::chrono::milliseconds(10));
    assert(serializedEndpoint->calls() == 1);
    assert(serializedEndpoint->maximumActive() == 1);
    serializedEndpoint->release();
    firstWorker.join();
    secondWorker.join();
    assert(firstRequestSucceeded && secondRequestSucceeded);
    assert(serializedEndpoint->calls() == 2);
    assert(serializedEndpoint->maximumActive() == 1);
    assert((firstReply == std::vector<uint8_t>{0x11, 0x5A}));
    assert((secondReply == std::vector<uint8_t>{0x22, 0x5A}));
    assert(serialized.close() == Result::Success);

    // Same-thread recursive synchronous IPC on one session must fail fast
    // instead of blocking forever on the session's non-recursive mutex.
    auto reentrantEndpoint = std::make_shared<ReentrantEndpoint>();
    Session reentrant(46, reentrantEndpoint);
    reentrantEndpoint->session = &reentrant;
    assert(reentrant.open() == Result::Success);
    reply = {0xE1};
    assert(reentrant.sendSyncRequest(request, sizeof(request), reply) ==
           Result::Success);
    assert(reentrantEndpoint->nestedResult == Result::SessionBusy);
    assert((reply == std::vector<uint8_t>{0x5A}));
    assert(reentrant.close() == Result::Success);

    // Cross-session nesting is permitted, while a call chain that returns to
    // an already-dispatching session is rejected before it can deadlock.
    // The outer endpoint then throws once to verify the dispatch-context
    // chain is restored before the next request on that same session.
    auto outerEndpoint = std::make_shared<NestedSessionEndpoint>();
    auto innerEndpoint = std::make_shared<NestedSessionEndpoint>();
    Session outer(47, outerEndpoint);
    Session inner(48, innerEndpoint);
    outerEndpoint->nestedSession = &inner;
    innerEndpoint->nestedSession = &outer;
    assert(outer.open() == Result::Success);
    assert(inner.open() == Result::Success);
    outerEndpoint->throwAfterNestedDispatch = true;
    reply = {0xCE};
    assert(outer.sendSyncRequest(request, sizeof(request), reply) ==
           Result::DispatchException);
    assert(innerEndpoint->nestedResult == Result::SessionBusy);
    assert((reply == std::vector<uint8_t>{0xCE}));
    outerEndpoint->throwAfterNestedDispatch = false;
    assert(outer.sendSyncRequest(request, sizeof(request), reply) ==
           Result::Success);
    assert(outerEndpoint->nestedResult == Result::Success);
    assert(innerEndpoint->nestedResult == Result::SessionBusy);
    assert((reply == std::vector<uint8_t>{0x6B}));
    assert(inner.close() == Result::Success);
    assert(outer.close() == Result::Success);

    assert(session.close() == Result::Success);
    assert(session.state() == State::Closed);
    assert(session.close() == Result::InvalidState);
    assert(session.sendSyncRequest(request, sizeof(request), reply) ==
           Result::InvalidState);
    assert(endpoint->calls == 4); // Empty, rejected and throwing calls are all dispatched.

    // Cross-thread A -> B and B -> A dispatch cycles must not deadlock.
    // Both outer endpoints reach a barrier before attempting the opposite
    // session, so both target dispatch mutexes are definitely held.
    {
        auto gate = std::make_shared<CrossThreadCycleGate>();
        auto endpointA = std::make_shared<CrossThreadCycleEndpoint>();
        auto endpointB = std::make_shared<CrossThreadCycleEndpoint>();
        endpointA->gate = gate;
        endpointB->gate = gate;
        endpointA->replyByte = 0xA1;
        endpointB->replyByte = 0xB2;
        Session crossA(70, endpointA);
        Session crossB(71, endpointB);
        endpointA->target = &crossB;
        endpointB->target = &crossA;
        assert(crossA.open() == Result::Success);
        assert(crossB.open() == Result::Success);

        bool outerAOk = false;
        bool outerBOk = false;
        std::vector<uint8_t> replyA{0x10};
        std::vector<uint8_t> replyB{0x20};
        const uint8_t requestA = 0x31;
        const uint8_t requestB = 0x32;
        std::thread workerA([&] {
            outerAOk = crossA.sendSyncRequest(&requestA, sizeof(requestA), replyA) == Result::Success;
        });
        std::thread workerB([&] {
            outerBOk = crossB.sendSyncRequest(&requestB, sizeof(requestB), replyB) == Result::Success;
        });
        workerA.join();
        workerB.join();

        assert(outerAOk && outerBOk);
        assert(endpointA->nestedResult == Result::SessionBusy);
        assert(endpointB->nestedResult == Result::SessionBusy);
        assert((replyA == std::vector<uint8_t>{0xA1}));
        assert((replyB == std::vector<uint8_t>{0xB2}));
        assert(crossA.close() == Result::Success);
        assert(crossB.close() == Result::Success);
    }

    return 0;
}
