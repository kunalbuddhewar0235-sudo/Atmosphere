#include "guest_svc_dispatcher.h"

#include <cassert>
#include <cstdint>
#include <stdexcept>

using namespace peanuts::cpu;

int main() {
    GuestSvcDispatcher dispatcher;
    GuestSvcContext context{};

    // The core registry contains only the two source-verified terminal services.
    GuestSvcDispatcher coreDispatcher;
    assert(registerCoreGuestSvcHandlers(coreDispatcher));
    assert(coreDispatcher.handlerCount() == 2);

    // The base lifecycle registry intentionally contains only terminal
    // ExitProcess/ExitThread handlers. GuestProcessExecutor composes the
    // process-owned event/handle/wait handlers separately; do not silently
    // register synchronization SVCs into this context-free base registry.
    constexpr uint32_t sourceDefinedSyncSvcIds[] = {
        0x11, // SignalEvent
        0x12, // ClearEvent
        0x16, // CloseHandle
        0x17, // ResetSignal
        0x18, // WaitSynchronization
        0x19, // CancelSynchronization
        0x45, // CreateEvent
        0x1A, // ArbitrateLock
        0x1B, // ArbitrateUnlock
        0x1C, // WaitProcessWideKeyAtomic
        0x1D, // SignalProcessWideKey
        0x34, // WaitForAddress
        0x35, // SignalToAddress
    };
    for (const uint32_t svcId : sourceDefinedSyncSvcIds) {
        assert(!coreDispatcher.hasVerifiedHandler(svcId));
        const auto unsupported = coreDispatcher.dispatch(svcId, context);
        assert(unsupported.disposition == GuestSvcDisposition::Unsupported);
        assert(unsupported.svcNumber == svcId);
    }
    assert(coreDispatcher.handlerCount() == 2);

    assert(coreDispatcher.hasVerifiedHandler(
        static_cast<uint32_t>(HorizonSvcId::ExitProcess)));
    assert(coreDispatcher.hasVerifiedHandler(
        static_cast<uint32_t>(HorizonSvcId::ExitThread)));
    assert(coreDispatcher.dispatch(
        static_cast<uint32_t>(HorizonSvcId::ExitProcess), context).disposition ==
        GuestSvcDisposition::ProcessExit);
    assert(coreDispatcher.dispatch(
        static_cast<uint32_t>(HorizonSvcId::ExitThread), context).disposition ==
        GuestSvcDisposition::ThreadExit);
    assert(!coreDispatcher.registerVerified(0x10000, "out of architectural range",
        [](GuestSvcContext&) { return GuestSvcDisposition::Handled; }));
    assert(coreDispatcher.dispatch(0x10000, context).disposition ==
        GuestSvcDisposition::Invalid);
    context.pc = 0x1004;
    context.sp = 0x7000;
    context.pstate = 0x3c5;
    context.x[0] = 11;
    context.x[1] = 31;

    // Unknown SVCs remain explicitly unsupported and do not mutate context.
    auto result = dispatcher.dispatch(0x1234, context);
    assert(result.disposition == GuestSvcDisposition::Unsupported);
    assert(result.svcNumber == 0x1234);
    assert(context.x[0] == 11 && context.x[1] == 31);

    // Evidence and a callable handler are mandatory; duplicate IDs are rejected.
    assert(!dispatcher.registerVerified(0x10, "", [](GuestSvcContext&) {
        return GuestSvcDisposition::Handled;
    }));
    assert(!dispatcher.registerVerified(0x10, "unit-test evidence", {}));
    assert(dispatcher.registerVerified(0x10, "unit-test: synthetic ABI fixture",
        [](GuestSvcContext& ctx) {
            ctx.x[0] = ctx.x[0] + ctx.x[1];
            ctx.x[1] = 0;
            return GuestSvcDisposition::Handled;
        }));
    assert(!dispatcher.registerVerified(0x10, "duplicate fixture",
        [](GuestSvcContext&) { return GuestSvcDisposition::Handled; }));
    assert(dispatcher.hasVerifiedHandler(0x10));
    assert(dispatcher.handlerCount() == 1);

    result = dispatcher.dispatch(0x10, context);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(result.svcNumber == 0x10);
    assert(context.x[0] == 42 && context.x[1] == 0);

    // Unknown and architecturally invalid immediates preserve every saved register.
    const auto beforeUnknown = context;
    result = dispatcher.dispatch(0xFFFF, context);
    assert(result.disposition == GuestSvcDisposition::Unsupported);
    assert(context.pc == beforeUnknown.pc && context.sp == beforeUnknown.sp &&
           context.pstate == beforeUnknown.pstate);
    for (unsigned i = 0; i < 8; ++i) assert(context.x[i] == beforeUnknown.x[i]);
    result = dispatcher.dispatch(0x10000, context);
    assert(result.disposition == GuestSvcDisposition::Invalid);
    for (unsigned i = 0; i < 8; ++i) assert(context.x[i] == beforeUnknown.x[i]);

    // Synthetic ABI fixture verifies x0-x7 are available to handlers and that
    // untouched registers survive a normal handled return.
    assert(dispatcher.registerVerified(0x13, "unit-test: x0-x7 register fixture",
        [](GuestSvcContext& ctx) {
            ctx.x[0] = ctx.x[0] + ctx.x[1];
            return GuestSvcDisposition::Handled;
        }));
    for (unsigned i = 0; i < 8; ++i) context.x[i] = 100 + i;
    result = dispatcher.dispatch(0x13, context);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(context.x[0] == 201);
    for (unsigned i = 1; i < 8; ++i) assert(context.x[i] == 100 + i);

    // A handler that mutates its working registers and then throws must not
    // leak a partial register snapshot or unwind across the runtime boundary.
    assert(dispatcher.registerVerified(0x14, "unit-test: throwing handler rollback",
        [](GuestSvcContext& ctx) -> GuestSvcDisposition {
            ctx.x[0] = 0xDEADBEEF;
            ctx.sp = 0xBAD0;
            ctx.pstate = 0xFFFFFFFFu;
            throw std::runtime_error("synthetic handler failure");
        }));
    const auto beforeThrowingHandler = context;
    result = dispatcher.dispatch(0x14, context);
    assert(result.disposition == GuestSvcDisposition::Invalid);
    assert(result.svcNumber == 0x14);
    assert(context.pc == beforeThrowingHandler.pc);
    assert(context.sp == beforeThrowingHandler.sp);
    assert(context.pstate == beforeThrowingHandler.pstate);
    for (unsigned i = 0; i < 8; ++i)
        assert(context.x[i] == beforeThrowingHandler.x[i]);

    // A registered handler returning Unsupported is also non-committing.
    assert(dispatcher.registerVerified(0x15, "unit-test: unsupported rollback",
        [](GuestSvcContext& ctx) {
            ctx.x[0] = 0;
            return GuestSvcDisposition::Unsupported;
        }));
    result = dispatcher.dispatch(0x15, context);
    assert(result.disposition == GuestSvcDisposition::Unsupported);
    assert(context.x[0] == beforeThrowingHandler.x[0]);

    // Blocking and thread-exit are distinct scheduler handoff outcomes;
    // this dispatcher does not itself implement a scheduler.
    assert(dispatcher.registerVerified(0x11, "unit-test: block disposition",
        [](GuestSvcContext&) { return GuestSvcDisposition::Blocked; }));
    assert(dispatcher.registerVerified(0x12, "unit-test: exit disposition",
        [](GuestSvcContext&) { return GuestSvcDisposition::ThreadExit; }));
    assert(dispatcher.dispatch(0x11, context).disposition ==
           GuestSvcDisposition::Blocked);
    assert(dispatcher.dispatch(0x12, context).disposition ==
           GuestSvcDisposition::ThreadExit);

    // Only a real SVC exit matching the saved guest PC can be converted.
    ExitRecord exit{};
    A64ThreadState state{};
    GuestSvcContext converted{};
    exit.kind = ExitKind::SupervisorCall;
    exit.svcNumber = 0x10;
    exit.guestPc = 0x2004;
    state.pc = 0x2004;
    state.sp = 0x8000;
    state.pstate = 0x3c5;
    state.x[0] = 7;
    state.x[7] = 99;
    assert(makeGuestSvcContext(exit, state, converted));
    assert(converted.pc == state.pc && converted.sp == state.sp);
    assert(converted.x[0] == 7 && converted.x[7] == 99);
    exit.kind = ExitKind::MemoryFault;
    assert(!makeGuestSvcContext(exit, state, converted));
    exit.kind = ExitKind::SupervisorCall;
    exit.guestPc++;
    assert(!makeGuestSvcContext(exit, state, converted));

    return 0;
}
