#include "guest_service_svc_adapter.h"
#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <memory>
#include <unordered_map>
#include <vector>

namespace {
class EchoEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    bool dispatch(const uint8_t* request, size_t requestSize,
                  std::vector<uint8_t>& reply) override {
        ++calls;
        sawExpectedRequest = requestSize == 0x1000 &&
            request[0] == 0x11 && request[1] == 0x22;
        reply = {0xA1, 0xB2, 0xC3};
        return true;
    }
    size_t calls = 0;
    bool sawExpectedRequest = false;
};

void putBuffer(peanuts::cpu::MappedGuestAddressSpace& memory,
               uint64_t address, uint8_t first, uint8_t second) {
    const std::array<uint8_t,2> bytes{{first,second}};
    assert(memory.write(address,bytes.data(),bytes.size()));
}
}

int main() {
    using peanuts::cpu::GuestSvcContext;
    using peanuts::cpu::GuestSvcDisposition;
    using peanuts::cpu::GuestSyncSvcAbi;
    using peanuts::runtime::GuestServiceSession;

    peanuts::cpu::MappedGuestAddressSpace memory(0x4000,0x4000);
    assert(memory.map(0x10000,0x2000,
        peanuts::cpu::GuestMemoryPermission::Read |
        peanuts::cpu::GuestMemoryPermission::Write));

    auto endpoint=std::make_shared<EchoEndpoint>();
    auto session=std::make_shared<GuestServiceSession>(77,endpoint);
    assert(session->open()==GuestServiceSession::Result::Success);

    std::unordered_map<uint32_t,std::shared_ptr<GuestServiceSession>> sessions;
    sessions.emplace(5,session);
    peanuts::cpu::GuestSvcDispatcher dispatcher;
    assert(peanuts::runtime::registerGuestSendSyncRequestWithUserBuffer(
        dispatcher,77,memory,[&](uint32_t handle) {
            const auto it=sessions.find(handle);
            return it==sessions.end()?std::shared_ptr<GuestServiceSession>{}:it->second;
        }));
    assert(!peanuts::runtime::registerGuestSendSyncRequestWithUserBuffer(
        dispatcher,77,memory,{}));
    assert(dispatcher.hasVerifiedHandler(0x22));

    constexpr uint64_t buffer=0x10000;
    putBuffer(memory,buffer,0x11,0x22);
    GuestSvcContext context{};
    context.x[0]=buffer;
    context.x[1]=0x1000;
    context.x[2]=5;
    auto result=dispatcher.dispatch(0x22,context);
    assert(result.disposition==GuestSvcDisposition::Handled);
    assert(context.x[0]==0);
    assert(endpoint->calls==1 && endpoint->sawExpectedRequest);
    std::array<uint8_t,3> reply{};
    assert(memory.read(buffer,reply.data(),reply.size()));
    assert((reply==std::array<uint8_t,3>{{0xA1,0xB2,0xC3}}));

    // A missing or foreign-process session is reported as InvalidHandle.
    context.x[0]=buffer; context.x[1]=0x1000; context.x[2]=99;
    result=dispatcher.dispatch(0x22,context);
    assert(result.disposition==GuestSvcDisposition::Handled);
    assert(context.x[0]==static_cast<uint32_t>(
        GuestSyncSvcAbi::Result::InvalidHandle));
    auto foreign=std::make_shared<GuestServiceSession>(88,endpoint);
    assert(foreign->open()==GuestServiceSession::Result::Success);
    sessions.emplace(6,foreign);
    context.x[0]=buffer; context.x[1]=0x1000; context.x[2]=6;
    result=dispatcher.dispatch(0x22,context);
    assert(result.disposition==GuestSvcDisposition::Handled);
    assert(context.x[0]==static_cast<uint32_t>(
        GuestSyncSvcAbi::Result::InvalidHandle));

    // Malformed user buffers fail closed before the endpoint is called.
    const size_t callsBefore=endpoint->calls;
    context.x[0]=buffer+1; context.x[1]=0x1000; context.x[2]=5;
    assert(dispatcher.dispatch(0x22,context).disposition==
           GuestSvcDisposition::Invalid);
    context.x[0]=buffer; context.x[1]=0;
    assert(dispatcher.dispatch(0x22,context).disposition==
           GuestSvcDisposition::Invalid);
    context.x[1]=0x1001;
    assert(dispatcher.dispatch(0x22,context).disposition==
           GuestSvcDisposition::Invalid);
    context.x[1]=GuestServiceSession::kMaximumMessageBytes+0x1000;
    assert(dispatcher.dispatch(0x22,context).disposition==
           GuestSvcDisposition::Invalid);
    context.x[0]=UINT64_MAX-0xFFF; context.x[1]=0x2000;
    assert(dispatcher.dispatch(0x22,context).disposition==
           GuestSvcDisposition::Invalid);
    assert(endpoint->calls==callsBefore);

    // The guest-visible adapter rejects a closed session without touching memory.
    assert(session->close()==GuestServiceSession::Result::Success);
    context.x[0]=buffer; context.x[1]=0x1000; context.x[2]=5;
    assert(dispatcher.dispatch(0x22,context).disposition==
           GuestSvcDisposition::Invalid);
    assert(endpoint->calls==callsBefore);
    return 0;
}
