#pragma once

#include "guest_process_sync_runtime.h"
#include "guest_sync_svc_abi.h"

#include <cstdint>
#include <utility>
#include <vector>

namespace peanuts::runtime {

inline peanuts::cpu::GuestSvcDisposition registerGuestSyncSvcHandlers(
    peanuts::cpu::GuestSvcDispatcher& dispatcher,
    GuestProcessSyncRuntime& runtime,
    peanuts::cpu::GuestAddressSpace& memory) {
    using peanuts::cpu::GuestSvcContext;
    using peanuts::cpu::GuestSvcDisposition;
    using peanuts::cpu::GuestSyncSvcAbi;
    using peanuts::cpu::HorizonSyncSvcId;
    using SvcResult = GuestSyncSvcAbi::Result;

    const auto setResult = [](GuestSvcContext& context, SvcResult result) {
        context.x[0] = static_cast<uint32_t>(result);
        return GuestSvcDisposition::Handled;
    };

    const auto add = [&dispatcher](HorizonSyncSvcId id, const char* name,
                                   peanuts::cpu::GuestSvcDispatcher::Handler handler) {
        return dispatcher.registerVerified(
            static_cast<uint32_t>(id), name, std::move(handler));
    };

    if (!add(HorizonSyncSvcId::SignalEvent,
             "Atmosphere svc_definition_macro.hpp: 0x11 SignalEvent; "
             "kern_svc_event.cpp: SignalEvent64",
             [&runtime, setResult](GuestSvcContext& context) {
                 return setResult(context,
                     runtime.signalEvent(
                         static_cast<uint32_t>(context.x[0])));
             })) {
        return GuestSvcDisposition::Invalid;
    }

    if (!add(HorizonSyncSvcId::ClearEvent,
             "Atmosphere svc_definition_macro.hpp: 0x12 ClearEvent; "
             "kern_svc_event.cpp: ClearEvent64",
             [&runtime, setResult](GuestSvcContext& context) {
                 return setResult(context,
                     runtime.clearEvent(
                         static_cast<uint32_t>(context.x[0])));
             })) {
        return GuestSvcDisposition::Invalid;
    }

    if (!add(HorizonSyncSvcId::CloseHandle,
             "Atmosphere svc_definition_macro.hpp: 0x16 CloseHandle; "
             "kern_svc_synchronization.cpp: CloseHandle64",
             [&runtime, setResult](GuestSvcContext& context) {
                 const bool closed = runtime.closeHandle(
                     static_cast<uint32_t>(context.x[0]));
                 return setResult(context, closed ? SvcResult::Success
                                                   : SvcResult::InvalidHandle);
             })) {
        return GuestSvcDisposition::Invalid;
    }

    if (!add(HorizonSyncSvcId::ResetSignal,
             "Atmosphere svc_definition_macro.hpp: 0x17 ResetSignal; "
             "kern_svc_synchronization.cpp: ResetSignal64",
             [&runtime, setResult](GuestSvcContext& context) {
                 const bool reset = runtime.resetSignal(
                     static_cast<uint32_t>(context.x[0]));
                 return setResult(context, reset ? SvcResult::Success
                                                 : SvcResult::InvalidHandle);
             })) {
        return GuestSvcDisposition::Invalid;
    }

    if (!add(HorizonSyncSvcId::WaitSynchronization,
             "Atmosphere svc_definition_macro.hpp: 0x18 WaitSynchronization; "
             "kern_svc_synchronization.cpp: WaitSynchronization64",
             [&runtime, &memory, setResult](GuestSvcContext& context) {
                 GuestSyncSvcAbi::WaitCall call{};
                 const auto decoded = GuestSyncSvcAbi::decodeWaitCall(
                     context, memory, call);
                 if (decoded == GuestSyncSvcAbi::DecodeError::OutOfRange)
                     return setResult(context, SvcResult::OutOfRange);
                 if (decoded == GuestSyncSvcAbi::DecodeError::InvalidPointer)
                     return setResult(context, SvcResult::InvalidPointer);

                 std::vector<uint32_t> handles(
                     call.handles.begin(),
                     call.handles.begin() + call.handleCount);
                 const auto wait = runtime.waitSynchronization(
                     context.threadId, handles, call.outIndexAddress, call.timeoutNs);

                 if (wait.disposition ==
                     GuestProcessSyncRuntime::WaitDisposition::Blocked) {
                     context.x[0] = static_cast<uint32_t>(SvcResult::Success);
                     return GuestSvcDisposition::Blocked;
                 }
                 if (wait.disposition ==
                     GuestProcessSyncRuntime::WaitDisposition::InvalidHandle)
                     return setResult(context, SvcResult::InvalidHandle);
                 if (wait.disposition ==
                     GuestProcessSyncRuntime::WaitDisposition::InvalidArgument)
                     return setResult(context, SvcResult::OutOfRange);
                 if (wait.disposition ==
                     GuestProcessSyncRuntime::WaitDisposition::InvalidState)
                     return setResult(context, SvcResult::InvalidState);
                 if (wait.disposition ==
                     GuestProcessSyncRuntime::WaitDisposition::ResourceFailure)
                     return setResult(context, SvcResult::OutOfResource);

                 if (wait.writeIndex && !GuestSyncSvcAbi::writeWaitIndex(
                         memory, call.outIndexAddress, wait.index))
                     return setResult(context, SvcResult::InvalidPointer);
                 return setResult(context, wait.result);
             })) {
        return GuestSvcDisposition::Invalid;
    }

    if (!add(HorizonSyncSvcId::CancelSynchronization,
             "Atmosphere svc_definition_macro.hpp: 0x19 CancelSynchronization; "
             "kern_svc_synchronization.cpp: CancelSynchronization64",
             [&runtime, setResult](GuestSvcContext& context) {
                 const bool cancelled = runtime.cancelSynchronization(
                     GuestSyncSvcAbi::decodeCancelHandle(context));
                 return setResult(context, cancelled ? SvcResult::Success
                                                     : SvcResult::InvalidHandle);
             })) {
        return GuestSvcDisposition::Invalid;
    }

    if (!add(HorizonSyncSvcId::CreateEvent,
             "Atmosphere svc_definition_macro.hpp: 0x45 CreateEvent; "
             "kern_svc_event.cpp: CreateEvent64",
             [&runtime, &memory, setResult](GuestSvcContext& context) {
                 const uint64_t writeAddress = context.x[0];
                 const uint64_t readAddress = context.x[1];
                 if (!GuestSyncSvcAbi::validateHandleOutputPointers(
                         memory, writeAddress, readAddress))
                     return setResult(context, SvcResult::InvalidPointer);

                 GuestProcessSyncRuntime::Handle writeHandle = 0;
                 GuestProcessSyncRuntime::Handle readHandle = 0;
                 const auto created = runtime.createEventPair(
                     writeHandle, readHandle);
                 if (created == GuestProcessHandleTable::Result::OutOfHandles)
                     return setResult(context, SvcResult::OutOfHandles);
                 if (created == GuestProcessHandleTable::Result::OutOfResource)
                     return setResult(context, SvcResult::OutOfResource);
                 if (created != GuestProcessHandleTable::Result::Success)
                     return setResult(context, SvcResult::InvalidState);

                 const bool writeOk = GuestSyncSvcAbi::writeHandle(
                     memory, writeAddress, writeHandle);
                 const bool readOk = writeOk && GuestSyncSvcAbi::writeHandle(
                     memory, readAddress, readHandle);
                 if (!writeOk || !readOk) {
                     runtime.closeHandle(writeHandle);
                     runtime.closeHandle(readHandle);
                     if (writeOk) {
                         const uint32_t zero = 0;
                         GuestSyncSvcAbi::writeHandle(memory, writeAddress, zero);
                     }
                     return setResult(context, SvcResult::InvalidPointer);
                 }
                 return setResult(context, SvcResult::Success);
             })) {
        return GuestSvcDisposition::Invalid;
    }

    return GuestSvcDisposition::Handled;
}

} // namespace peanuts::runtime
