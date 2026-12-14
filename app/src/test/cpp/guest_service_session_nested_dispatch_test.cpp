#include "guest_service_session.h"
#include <cassert>
#include <cstdint>
#include <memory>
#include <vector>

using peanuts::runtime::GuestIpcServiceEndpoint;
using peanuts::runtime::GuestServiceSession;

namespace {
class NestedCallEndpoint final : public GuestIpcServiceEndpoint {
public:
    GuestServiceSession* target = nullptr;
    GuestServiceSession::Result nestedResult =
        GuestServiceSession::Result::InvalidState;

    bool dispatch(const uint8_t*, size_t, std::vector<uint8_t>& reply) override {
        if (target == nullptr) return false;
        const uint8_t nestedRequest = 0x5A;
        std::vector<uint8_t> nestedReply;
        nestedResult = target->sendSyncRequest(
            &nestedRequest, sizeof(nestedRequest), nestedReply);
        reply = {0xA5};
        return true;
    }
};
}

int main() {
    // A -> B -> A is a cross-session call cycle. The nested A request must
    // fail fast with SessionBusy, while both outer endpoint frames complete.
    auto endpointA = std::make_shared<NestedCallEndpoint>();
    auto endpointB = std::make_shared<NestedCallEndpoint>();
    GuestServiceSession sessionA(73, endpointA);
    GuestServiceSession sessionB(73, endpointB);
    endpointA->target = &sessionB;
    endpointB->target = &sessionA;

    assert(sessionA.open() == GuestServiceSession::Result::Success);
    assert(sessionB.open() == GuestServiceSession::Result::Success);

    const uint8_t request = 0x11;
    std::vector<uint8_t> reply{0xCC};
    assert(sessionA.sendSyncRequest(&request, sizeof(request), reply) ==
           GuestServiceSession::Result::Success);
    assert(endpointA->nestedResult == GuestServiceSession::Result::Success);
    assert(endpointB->nestedResult == GuestServiceSession::Result::SessionBusy);
    assert((reply == std::vector<uint8_t>{0xA5}));

    assert(sessionA.close() == GuestServiceSession::Result::Success);
    assert(sessionB.close() == GuestServiceSession::Result::Success);
    return 0;
}
