#pragma once

#include "guest_address_space.h"
#include "guest_service_session.h"
#include "guest_svc_dispatcher.h"
#include "guest_sync_svc_abi.h"

#include <cstddef>
#include <cstdint>
#include <functional>
#include <limits>
#include <memory>
#include <vector>

namespace peanuts::runtime {

// A process-owned handle resolver. Its lifetime must cover the dispatcher.
// This adapter is intentionally transport-neutral: it does not decode HIPC/TIPC
// headers or implement named-port discovery.
using GuestServiceSessionLookup =
    std::function<std::shared_ptr<GuestServiceSession>(uint32_t)>;

inline constexpr uint32_t kSendSyncRequestWithUserBufferSvc = 0x22;
inline constexpr uint64_t kGuestIpcPageSize = 0x1000;

// Registers only the source-verified SVC 0x22 register contract:
// x0=message buffer VA, x1=buffer size, x2=session handle.
// The 4 KiB alignment/size checks follow kern_svc_ipc.cpp. Invalid handles use
// the existing verified InvalidHandle result. Other host/service failures are
// fail-closed as Invalid rather than assigned guessed Horizon result values.
// This adapter is a tested bridge primitive; production process-handle-table
// wiring and the complete HIPC/TIPC transport remain separate work.
inline bool registerGuestSendSyncRequestWithUserBuffer(
    peanuts::cpu::GuestSvcDispatcher& dispatcher,
    uint64_t ownerProcessId,
    peanuts::cpu::GuestAddressSpace& memory,
    GuestServiceSessionLookup lookup) {
    using peanuts::cpu::GuestSvcContext;
    using peanuts::cpu::GuestSvcDisposition;
    using InvalidHandle = peanuts::cpu::GuestSyncSvcAbi::Result;

    if (ownerProcessId == 0 || !lookup) return false;
    return dispatcher.registerVerified(
        kSendSyncRequestWithUserBufferSvc,
        "Atmosphere svc_definition_macro.hpp: SVC 0x22 SendSyncRequestWithUserBuffer; "
        "libmesosphere/source/svc/kern_svc_ipc.cpp: SendSyncRequestWithUserBuffer64",
        [&memory, ownerProcessId, lookup = std::move(lookup)](
            GuestSvcContext& context) -> GuestSvcDisposition {
            const uint64_t messageAddress = context.x[0];
            const uint64_t messageSize = context.x[1];
            const uint32_t sessionHandle = static_cast<uint32_t>(context.x[2]);

            if (messageAddress == 0 ||
                messageAddress % kGuestIpcPageSize != 0 ||
                messageSize == 0 ||
                messageSize % kGuestIpcPageSize != 0 ||
                messageAddress > std::numeric_limits<uint64_t>::max() - messageSize ||
                messageSize > GuestServiceSession::kMaximumMessageBytes ||
                messageSize > std::numeric_limits<size_t>::max()) {
                return GuestSvcDisposition::Invalid;
            }

            std::shared_ptr<GuestServiceSession> session;
            try {
                session = lookup(sessionHandle);
            } catch (...) {
                return GuestSvcDisposition::Invalid;
            }
            if (!session || session->ownerProcessId() != ownerProcessId) {
                context.x[0] = static_cast<uint32_t>(InvalidHandle::InvalidHandle);
                return GuestSvcDisposition::Handled;
            }
            if (session->state() != GuestServiceSession::State::Open)
                return GuestSvcDisposition::Invalid;

            const size_t size = static_cast<size_t>(messageSize);
            if (!memory.validateWrite(messageAddress, size))
                return GuestSvcDisposition::Invalid;

            try {
                std::vector<uint8_t> request(size);
                if (!memory.read(messageAddress, request.data(), request.size()))
                    return GuestSvcDisposition::Invalid;

                std::vector<uint8_t> reply;
                if (session->sendSyncRequest(
                        request.data(), request.size(), reply) !=
                    GuestServiceSession::Result::Success) {
                    return GuestSvcDisposition::Invalid;
                }
                if (reply.size() > size)
                    return GuestSvcDisposition::Invalid;
                if (!reply.empty() &&
                    !memory.write(messageAddress, reply.data(), reply.size())) {
                    return GuestSvcDisposition::Invalid;
                }
            } catch (...) {
                return GuestSvcDisposition::Invalid;
            }

            context.x[0] = 0; // Horizon ResultSuccess
            return GuestSvcDisposition::Handled;
        });
}

} // namespace peanuts::runtime
