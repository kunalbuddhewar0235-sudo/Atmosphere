#pragma once

#include "guest_process_sync_runtime.h"
#include "guest_sync_svc_abi.h"

#include <cstdint>
#include <utility>

namespace peanuts::runtime {

enum class HorizonThreadSvcId : uint32_t {
    CreateThread = 0x08,
    StartThread = 0x09,
};

class GuestThreadSvcAbi {
public:
    enum class Result : uint32_t {
        Success = 0,
        InvalidPriority = (112u << 9u) | 1u,
        InvalidCoreId = (113u << 9u) | 1u,
        InvalidHandle = (114u << 9u) | 1u,
        InvalidPointer = (115u << 9u) | 1u,
        InvalidState = (125u << 9u) | 1u,
        OutOfHandles = (105u << 9u) | 1u,
        OutOfResource = (103u << 9u) | 1u,
        LimitReached = (132u << 9u) | 1u,
    };

    enum class CreateResult : uint8_t {
        Created,
        InvalidState,
        InvalidCoreId,
        InvalidPriority,
        LimitReached,
        OutOfHandles,
        OutOfResource,
    };

    static constexpr int32_t HighestPriority = 0;
    static constexpr int32_t LowestPriority = 63;
    static constexpr int32_t IdealCoreUseProcessValue = -2;
    static constexpr int32_t VirtualCoreCount = 4;

    static_assert(static_cast<uint32_t>(Result::InvalidPriority) == 0xE001u);
    static_assert(static_cast<uint32_t>(Result::InvalidCoreId) == 0xE201u);
    static_assert(static_cast<uint32_t>(Result::InvalidHandle) == 0xE401u);
    static_assert(static_cast<uint32_t>(Result::InvalidPointer) == 0xE601u);
    static_assert(static_cast<uint32_t>(Result::InvalidState) == 0xFA01u);
    static_assert(static_cast<uint32_t>(Result::OutOfHandles) == 0xD201u);
    static_assert(static_cast<uint32_t>(Result::OutOfResource) == 0xCE01u);
    static_assert(static_cast<uint32_t>(Result::LimitReached) == 0x10801u);
};

template <typename Executor>
peanuts::cpu::GuestSvcDisposition registerGuestThreadSvcHandlers(
    peanuts::cpu::GuestSvcDispatcher& dispatcher,
    Executor& executor,
    peanuts::cpu::GuestAddressSpace& memory) {
    using peanuts::cpu::GuestSvcContext;
    using peanuts::cpu::GuestSvcDisposition;
    using peanuts::cpu::GuestSyncSvcAbi;
    using Result = GuestThreadSvcAbi::Result;

    const auto setResult = [](GuestSvcContext& context, Result result) {
        context.x[0] = static_cast<uint32_t>(result);
        return GuestSvcDisposition::Handled;
    };
    const auto add = [&dispatcher](
        HorizonThreadSvcId id, const char* evidence,
        peanuts::cpu::GuestSvcDispatcher::Handler handler) {
        return dispatcher.registerVerified(
            static_cast<uint32_t>(id), evidence, std::move(handler));
    };

    if (!add(HorizonThreadSvcId::CreateThread,
             "Atmosphere svc_definition_macro.hpp: 0x08 CreateThread; "
             "libmesosphere/source/svc/kern_svc_thread.cpp: CreateThread64",
             [&executor, &memory, setResult](GuestSvcContext& context) {
        const uint64_t outputAddress = context.x[0];
        const uint64_t entryPoint = context.x[1];
        const uint64_t argument = context.x[2];
        const uint64_t userStackPointer = context.x[3];
        const uint32_t priorityArgument = static_cast<uint32_t>(context.x[4]);
        const uint32_t requestedCore = static_cast<uint32_t>(context.x[5]);

        // Preserve Atmosphere's CreateThread validation order: resolve the
        // process-ideal-core sentinel and enforce the current process core mask
        // before priority validation. Never silently route -2 to core zero.
        int32_t coreId = 0;
        if (!executor.resolveGuestThreadCoreId(requestedCore, coreId))
            return setResult(context, Result::InvalidCoreId);

        // The output handle is intentionally written only after child-thread
        // initialization, so resource errors retain precedence over bad output.
        if (priorityArgument >
            static_cast<uint32_t>(GuestThreadSvcAbi::LowestPriority))
            return setResult(context, Result::InvalidPriority);
        const int32_t priority = static_cast<int32_t>(priorityArgument);
        if (!executor.isGuestThreadPriorityAllowed(priority))
            return setResult(context, Result::InvalidPriority);

        // Match the kernel's late output-handle publication: initialize and
        // register the child first, then write its handle. If that final guest
        // write fails, discard the still-unstarted child and all its resources.

        // KThreadContext::Initialize aligns the supplied user stack pointer
        // down to a 16-byte boundary before constructing the user context.
        const uint64_t alignedUserStackPointer = userStackPointer & ~uint64_t{0xFu};
        if ((entryPoint & 3u) != 0 || !userStackPointer ||
            alignedUserStackPointer < 16u)
            return setResult(context, Result::InvalidPointer);
        uint32_t firstInstruction = 0;
        if (!memory.fetchCode(entryPoint, firstInstruction) ||
            !memory.validateWrite(alignedUserStackPointer - 16u, 16u))
            return setResult(context, Result::InvalidPointer);

        uint64_t threadId = 0;
        GuestProcessSyncRuntime::Handle threadHandle = 0;
        const auto createResult = executor.createGuestThread(
            context.threadId, entryPoint, argument, alignedUserStackPointer,
            priority, coreId, threadId, threadHandle);
        switch (createResult) {
            case GuestThreadSvcAbi::CreateResult::Created:
                break;
            case GuestThreadSvcAbi::CreateResult::InvalidState:
                return setResult(context, Result::InvalidState);
            case GuestThreadSvcAbi::CreateResult::InvalidCoreId:
                return setResult(context, Result::InvalidCoreId);
            case GuestThreadSvcAbi::CreateResult::InvalidPriority:
                return setResult(context, Result::InvalidPriority);
            case GuestThreadSvcAbi::CreateResult::LimitReached:
                return setResult(context, Result::LimitReached);
            case GuestThreadSvcAbi::CreateResult::OutOfHandles:
                return setResult(context, Result::OutOfHandles);
            case GuestThreadSvcAbi::CreateResult::OutOfResource:
                return setResult(context, Result::OutOfResource);
        }

        if (!GuestSyncSvcAbi::writeHandle(memory, outputAddress, threadHandle)) {
            // If rollback cannot be proven complete, fail the SVC boundary.
            // The production dispatcher turns this into a terminal process fault;
            // never report an ordinary InvalidPointer while leaking a child.
            if (!executor.discardUnstartedGuestThread(threadId, threadHandle))
                return GuestSvcDisposition::Invalid;
            return setResult(context, Result::InvalidPointer);
        }
        return setResult(context, Result::Success);
    })) {
        return GuestSvcDisposition::Invalid;
    }

    if (!add(HorizonThreadSvcId::StartThread,
             "Atmosphere svc_definition_macro.hpp: 0x09 StartThread; "
             "libmesosphere/source/svc/kern_svc_thread.cpp: StartThread64",
             [&executor, setResult](GuestSvcContext& context) {
        const auto result = executor.startGuestThread(
            static_cast<uint32_t>(context.x[0]));
        if (result == Executor::GuestThreadStartResult::InvalidHandle)
            return setResult(context, Result::InvalidHandle);
        if (result == Executor::GuestThreadStartResult::InvalidState)
            return setResult(context, Result::InvalidState);
        return setResult(context, Result::Success);
    })) {
        return GuestSvcDisposition::Invalid;
    }

    return GuestSvcDisposition::Handled;
}

} // namespace peanuts::runtime
