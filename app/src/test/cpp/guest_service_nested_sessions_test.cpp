#include "guest_service_session.h"

#include <cassert>
#include <cstdint>
#include <functional>
#include <memory>
#include <vector>
#include <utility>

using peanuts::runtime::GuestIpcServiceEndpoint;
using peanuts::runtime::GuestServiceSession;

namespace {
class CallbackEndpoint final : public GuestIpcServiceEndpoint {
public:
    explicit CallbackEndpoint(
        std::function<bool(std::vector<uint8_t>&)> callback)
        : callback_(std::move(callback)) {}

    bool dispatch(const uint8_t*, size_t,
                  std::vector<uint8_t>& reply) override {
        return callback_(reply);
    }

private:
    std::function<bool(std::vector<uint8_t>&)> callback_;
};
}

int main() {
    GuestServiceSession* outer = nullptr;
    GuestServiceSession* inner = nullptr;
    GuestServiceSession::Result callbackIntoOuter =
        GuestServiceSession::Result::InvalidState;

    auto innerEndpoint = std::make_shared<CallbackEndpoint>(
        [&callbackIntoOuter, &outer](std::vector<uint8_t>& reply) {
            const uint8_t nestedRequest = 0xC3;
            std::vector<uint8_t> nestedReply{0xEE};
            callbackIntoOuter = outer->sendSyncRequest(
                &nestedRequest, sizeof(nestedRequest), nestedReply);
            // Re-entering the already-active outer session is rejected, while
            // this inner endpoint can still complete its own reply normally.
            assert((nestedReply == std::vector<uint8_t>{0xEE}));
            reply = {0xB2};
            return true;
        });
    GuestServiceSession innerSession(202, innerEndpoint);
    inner = &innerSession;

    auto outerEndpoint = std::make_shared<CallbackEndpoint>(
        [&inner](std::vector<uint8_t>& reply) {
            const uint8_t nestedRequest = 0xA1;
            std::vector<uint8_t> nestedReply;
            const auto result = inner->sendSyncRequest(
                &nestedRequest, sizeof(nestedRequest), nestedReply);
            assert(result == GuestServiceSession::Result::Success);
            assert((nestedReply == std::vector<uint8_t>{0xB2}));
            reply = {0xA1, nestedReply[0]};
            return true;
        });
    GuestServiceSession outerSession(101, outerEndpoint);
    outer = &outerSession;

    assert(outerSession.open() == GuestServiceSession::Result::Success);
    assert(innerSession.open() == GuestServiceSession::Result::Success);

    const uint8_t request = 0x55;
    std::vector<uint8_t> reply{0xDD};
    const auto result = outerSession.sendSyncRequest(
        &request, sizeof(request), reply);

    assert(result == GuestServiceSession::Result::Success);
    assert((reply == std::vector<uint8_t>{0xA1, 0xB2}));
    assert(callbackIntoOuter == GuestServiceSession::Result::SessionBusy);

    assert(innerSession.close() == GuestServiceSession::Result::Success);
    assert(outerSession.close() == GuestServiceSession::Result::Success);
    return 0;
}
