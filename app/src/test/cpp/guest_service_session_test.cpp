#include "guest_service_session.h"

#include <cassert>
#include <cstdint>
#include <memory>
#include <stdexcept>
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

class OversizedReplyEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    bool dispatch(const uint8_t*, size_t,
                  std::vector<uint8_t>& reply) override {
        reply.assign(peanuts::runtime::GuestServiceSession::kMaximumMessageBytes + 1u, 0);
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

    assert(session.close() == Result::Success);
    assert(session.state() == State::Closed);
    assert(session.close() == Result::InvalidState);
    assert(session.sendSyncRequest(request, sizeof(request), reply) ==
           Result::InvalidState);
    assert(endpoint->calls == 4); // Empty, rejected and throwing calls are all dispatched.
    return 0;
}
