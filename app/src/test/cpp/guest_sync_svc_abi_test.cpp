#include "guest_sync_svc_abi.h"
#include "mapped_guest_address_space.h"
#include <array>
#include <cassert>
#include <cstdint>
using namespace peanuts::cpu;
int main() {
    static_assert(static_cast<uint32_t>(HorizonSyncSvcId::SignalEvent) == 0x11);
    static_assert(static_cast<uint32_t>(HorizonSyncSvcId::ClearEvent) == 0x12);
    static_assert(static_cast<uint32_t>(HorizonSyncSvcId::CloseHandle) == 0x16);
    static_assert(static_cast<uint32_t>(HorizonSyncSvcId::ResetSignal) == 0x17);
    static_assert(static_cast<uint32_t>(HorizonSyncSvcId::WaitSynchronization) == 0x18);
    static_assert(static_cast<uint32_t>(HorizonSyncSvcId::CancelSynchronization) == 0x19);
    static_assert(static_cast<uint32_t>(HorizonSyncSvcId::CreateEvent) == 0x45);
    static_assert(GuestSyncSvcAbi::MaxWaitHandles == 0x40);
    constexpr auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    MappedGuestAddressSpace memory(4096);
    assert(memory.map(0x1000, 0x100, rw));
    const std::array<uint8_t, 8> handles{{0x21, 0, 0, 0, 0x43, 0, 0, 0}};
    assert(memory.write(0x1010, handles.data(), handles.size()));
    GuestSvcContext context{};
    context.x[0] = 0x1020;
    context.x[1] = 0x1010;
    context.x[2] = 2;
    context.x[3] = UINT64_MAX;
    GuestSyncSvcAbi::WaitCall call{};
    assert(GuestSyncSvcAbi::decodeWaitCall(context, memory, call) ==
           GuestSyncSvcAbi::DecodeError::None);
    assert(call.outIndexAddress == 0x1020 && call.handlesAddress == 0x1010);
    assert(call.handleCount == 2 && call.timeoutNs == -1);
    assert(call.handles[0] == 0x21 && call.handles[1] == 0x43);
    context.x[1] = 0;
    context.x[2] = static_cast<uint64_t>(static_cast<uint32_t>(-1));
    assert(GuestSyncSvcAbi::decodeWaitCall(context, memory, call) ==
           GuestSyncSvcAbi::DecodeError::OutOfRange);
    context.x[2] = GuestSyncSvcAbi::MaxWaitHandles + 1;
    assert(GuestSyncSvcAbi::decodeWaitCall(context, memory, call) ==
           GuestSyncSvcAbi::DecodeError::OutOfRange);
    context.x[1] = 0;
    context.x[2] = 0;
    context.x[3] = 0;
    assert(GuestSyncSvcAbi::decodeWaitCall(context, memory, call) ==
           GuestSyncSvcAbi::DecodeError::None);
    assert(call.handleCount == 0 && call.handlesAddress == 0 && call.timeoutNs == 0);
    context.x[1] = 0x9000;
    context.x[2] = 1;
    assert(GuestSyncSvcAbi::decodeWaitCall(context, memory, call) ==
           GuestSyncSvcAbi::DecodeError::InvalidPointer);
    assert(GuestSyncSvcAbi::writeWaitIndex(memory, 0x1020, 1));
    std::array<uint8_t, 4> indexBytes{};
    assert(memory.read(0x1020, indexBytes.data(), indexBytes.size()));
    assert(indexBytes[0] == 1 && indexBytes[1] == 0 &&
           indexBytes[2] == 0 && indexBytes[3] == 0);
    assert(!GuestSyncSvcAbi::writeWaitIndex(memory, 0x9000, 0));
    context.x[0] = 0x12345678ABCDEF01ull;
    assert(GuestSyncSvcAbi::decodeCancelHandle(context) == 0xABCDEF01u);
    using SvcResult = GuestSyncSvcAbi::Result;
    assert(static_cast<uint32_t>(SvcResult::Success) == 0);
    assert(static_cast<uint32_t>(SvcResult::InvalidHandle) == 0xE401u);
    assert(static_cast<uint32_t>(SvcResult::InvalidPointer) == 0xE601u);
    assert(static_cast<uint32_t>(SvcResult::TimedOut) == 0xEA01u);
    assert(static_cast<uint32_t>(SvcResult::Cancelled) == 0xEC01u);
    assert(static_cast<uint32_t>(SvcResult::OutOfRange) == 0xEE01u);
    assert(static_cast<uint32_t>(SvcResult::SessionClosed) == 0xF601u);
    assert(static_cast<uint32_t>(SvcResult::OutOfHandles) == 0xD201u);
    assert(static_cast<uint32_t>(SvcResult::OutOfResource) == 0xCE01u);
    assert(static_cast<uint32_t>(SvcResult::LimitReached) == 0x10801u);
    assert(static_cast<uint32_t>(SvcResult::InvalidState) == 0xFA01u);
    assert(static_cast<uint32_t>(SvcResult::TerminationRequested) == 0x7601u);
    assert(GuestSyncSvcAbi::normalizeWaitResult(SvcResult::SessionClosed) ==
           SvcResult::Success);
    assert(GuestSyncSvcAbi::normalizeWaitResult(SvcResult::Cancelled) ==
           SvcResult::Cancelled);
    return 0;
}
