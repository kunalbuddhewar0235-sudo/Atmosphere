#include "guest_process_scheduler.h"
#include "guest_sync_svc_handlers.h"
#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <memory>
#include <type_traits>
#include <utility>
#include <vector>

using namespace peanuts::cpu;
using namespace peanuts::runtime;

class SyncDispatchTestExecutor {
public:
    using ThreadRecord = GuestProcessSession::ThreadRecord;

    bool initialize() {
        auto memory = std::make_unique<MappedGuestAddressSpace>(4096);
        if (!memory->map(0x1000, 0x400,
                         GuestMemoryPermission::Read | GuestMemoryPermission::Write) ||
            !memory->map(0x2000, 0x100, GuestMemoryPermission::Read)) return false;
        return session_.create(std::move(memory)) &&
               session_.beginLoading() && session_.finishLoading();
    }

    bool addThread(uint64_t id) {
        A64ThreadState context{};
        context.pc = 0x2004;
        if (!session_.addThread(id, context)) return false;
        GuestProcessSyncRuntime::Handle handle = 0;
        return syncRuntime_.registerThread(id, handle);
    }

    bool blockForWait(uint64_t id) {
        ThreadRecord record{};
        if (!session_.thread(id, record)) return false;
        record.context.pc = 0x3004;
        ExitRecord exit{};
        exit.kind = ExitKind::SupervisorCall;
        exit.svcNumber = static_cast<uint32_t>(HorizonSyncSvcId::WaitSynchronization);
        exit.guestPc = record.context.pc;
        return session_.blockReadyThread(id, record.context, exit);
    }

    GuestProcessSession::State state() const { return session_.state(); }
    bool thread(uint64_t id, ThreadRecord& output) const {
        return session_.thread(id, output);
    }
    // Match the production executor's scoped address-space access. The
    // scheduler's completion bridge writes wait results through this callback
    // so memory cannot escape the executor's ownership boundary.
    template <typename Callback>
    bool withAddressSpace(Callback&& callback) {
        using Return = decltype(std::forward<Callback>(callback)(
            std::declval<GuestAddressSpace&>()));
        static_assert(!std::is_reference<Return>::value &&
                          !std::is_pointer<Return>::value,
                      "withAddressSpace callbacks must not return borrowed storage");
        static_assert(std::is_void<Return>::value ||
                          std::is_convertible<Return, bool>::value,
                      "withAddressSpace callbacks must return void or a bool-convertible result");
        auto* memory = session_.addressSpace();
        if (!memory) return false;
        if constexpr (std::is_void<Return>::value) {
            std::forward<Callback>(callback)(*memory);
            return true;
        } else {
            return static_cast<bool>(std::forward<Callback>(callback)(*memory));
        }
    }

    GuestAddressSpace* addressSpace() { return session_.addressSpace(); }
    bool resumeThread(uint64_t id) { return session_.resumeThread(id); }
    bool resumeThreadWithContext(uint64_t id, const A64ThreadState& context) {
        return session_.resumeThreadWithContext(id, context);
    }
    GuestSvcResult dispatchSvc(uint64_t, const ExitRecord& exit) {
        return {GuestSvcDisposition::Invalid, exit.svcNumber};
    }
    GuestProcessSyncRuntime& syncRuntime() { return syncRuntime_; }

    // Match the production executor's serialized sync-runtime callback. The
    // scheduler discovers this hook to deliver queued wait completions before
    // selecting the next runnable thread.
    template <typename Callback>
    auto withSyncRuntime(Callback&& callback)
        -> decltype(std::forward<Callback>(callback)(
            std::declval<GuestProcessSyncRuntime&>())) {
        using Return = decltype(std::forward<Callback>(callback)(
            std::declval<GuestProcessSyncRuntime&>()));
        static_assert(!std::is_reference<Return>::value &&
                          !std::is_pointer<Return>::value,
                      "withSyncRuntime callbacks must not return borrowed storage");
        return std::forward<Callback>(callback)(syncRuntime_);
    }

    ExitRecord runSlice(uint64_t, uint64_t) {
        ExitRecord exit{};
        exit.kind = ExitKind::SliceBudgetExhausted;
        exit.guestPc = 0x3004;
        return exit;
    }

private:
    GuestProcessSession session_;
    GuestProcessSyncRuntime syncRuntime_;
};

static uint32_t readU32(GuestAddressSpace& memory, uint64_t address) {
    std::array<uint8_t, 4> bytes{};
    assert(memory.read(address, bytes.data(), bytes.size()));
    return static_cast<uint32_t>(bytes[0]) |
           (static_cast<uint32_t>(bytes[1]) << 8u) |
           (static_cast<uint32_t>(bytes[2]) << 16u) |
           (static_cast<uint32_t>(bytes[3]) << 24u);
}

static void writeU32(GuestAddressSpace& memory, uint64_t address, uint32_t value) {
    assert(GuestSyncSvcAbi::writeHandle(memory, address, value));
}

int main() {
    using Svc = HorizonSyncSvcId;
    using Result = GuestSyncSvcAbi::Result;

    SyncDispatchTestExecutor executor;
    assert(executor.initialize());
    assert(executor.addThread(10));
    assert(executor.addThread(20));

    GuestSvcDispatcher dispatcher;
    assert(registerCoreGuestSvcHandlers(dispatcher));
    assert(registerGuestSyncSvcHandlers(
        dispatcher, executor.syncRuntime(), *executor.addressSpace()) ==
        GuestSvcDisposition::Handled);
    assert(dispatcher.handlerCount() == 9);

    // Scoped access propagates memory-operation failures while retaining
    // support for callbacks that only need a valid address-space scope.
    uint8_t readableProbe = 0;
    assert(executor.withAddressSpace([&](GuestAddressSpace& scopedMemory) {
        return scopedMemory.read(0x2000, &readableProbe, sizeof(readableProbe));
    }));
    assert(!executor.withAddressSpace([](GuestAddressSpace& scopedMemory) {
        uint8_t missing = 0;
        return scopedMemory.read(0x3000, &missing, sizeof(missing));
    }));
    bool callbackRan = false;
    assert(executor.withAddressSpace([&](GuestAddressSpace&) {
        callbackRan = true;
    }));
    assert(callbackRan);

    auto& memory = *executor.addressSpace();
    auto& runtime = executor.syncRuntime();

    // CreateEvent returns distinct writable and readable handles sharing one
    // synchronization object, and validates both output ranges before allocation.
    GuestSvcContext create{};
    create.x[0] = 0x1000;
    create.x[1] = 0x1004;
    auto result = dispatcher.dispatch(static_cast<uint32_t>(Svc::CreateEvent), create);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(create.x[0] == static_cast<uint32_t>(Result::Success));
    const uint32_t writeHandle = readU32(memory, 0x1000);
    const uint32_t readHandle = readU32(memory, 0x1004);
    assert(writeHandle != 0 && readHandle != 0 && writeHandle != readHandle);
    assert(runtime.handleTable().isValid(writeHandle));
    assert(runtime.handleTable().isValid(readHandle));

    // SignalEvent requires the writable handle. The readable handle remains
    // waitable but cannot be used to signal the event.
    GuestSvcContext signal{};
    signal.x[0] = readHandle;
    result = dispatcher.dispatch(static_cast<uint32_t>(Svc::SignalEvent), signal);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(signal.x[0] == static_cast<uint32_t>(Result::InvalidHandle));
    signal.x[0] = writeHandle;
    result = dispatcher.dispatch(static_cast<uint32_t>(Svc::SignalEvent), signal);
    assert(signal.x[0] == static_cast<uint32_t>(Result::Success));

    // WaitSynchronization on the already-signaled read handle completes
    // immediately and writes the caller-order index to guest memory.
    writeU32(memory, 0x1020, readHandle);
    GuestSvcContext wait{};
    wait.threadId = 10;
    wait.x[0] = 0x1010;
    wait.x[1] = 0x1020;
    wait.x[2] = 1;
    wait.x[3] = static_cast<uint64_t>(-1ll);
    result = dispatcher.dispatch(static_cast<uint32_t>(Svc::WaitSynchronization), wait);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(wait.x[0] == static_cast<uint32_t>(Result::Success));
    assert(readU32(memory, 0x1010) == 0);

    // ResetSignal only accepts the readable handle (or a process object);
    // ClearEvent accepts either event endpoint.
    GuestSvcContext reset{};
    reset.x[0] = writeHandle;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::ResetSignal), reset);
    assert(reset.x[0] == static_cast<uint32_t>(Result::InvalidHandle));
    reset.x[0] = readHandle;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::ResetSignal), reset);
    assert(reset.x[0] == static_cast<uint32_t>(Result::Success));
    GuestSvcContext clear{};
    clear.x[0] = readHandle;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::ClearEvent), clear);
    assert(clear.x[0] == static_cast<uint32_t>(Result::Success));

    // A non-signaled wait is parked in the process sync runtime. A later
    // SignalEvent creates a completion, which the scheduler automatically
    // delivers before its next selection boundary.
    writeU32(memory, 0x1024, readHandle);
    GuestSvcContext pendingWait{};
    pendingWait.threadId = 10;
    pendingWait.x[0] = 0x1014;
    pendingWait.x[1] = 0x1024;
    pendingWait.x[2] = 1;
    pendingWait.x[3] = static_cast<uint64_t>(-1ll);
    result = dispatcher.dispatch(
        static_cast<uint32_t>(Svc::WaitSynchronization), pendingWait);
    assert(result.disposition == GuestSvcDisposition::Blocked);
    assert(pendingWait.x[0] == static_cast<uint32_t>(Result::Success));
    assert(runtime.pendingWaitCount() == 1);
    assert(executor.blockForWait(10));

    signal.x[0] = writeHandle;
    signal.threadId = 20;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::SignalEvent), signal);
    assert(signal.x[0] == static_cast<uint32_t>(Result::Success));
    assert(runtime.queuedCompletionCount() == 1);

    GuestRoundRobinScheduler<SyncDispatchTestExecutor> scheduler(executor);
    // Scheduler admission is explicit: the blocked waiter is not runnable,
    // while thread 20 is Ready and must be queued before the first pump.
    assert(scheduler.enqueueReadyThread(20));
    const auto pump = scheduler.runNextSliceWithServices(1);
    assert(pump.disposition == GuestRoundRobinScheduler<
        SyncDispatchTestExecutor>::Disposition::SliceBudgetYield);
    SyncDispatchTestExecutor::ThreadRecord resumed{};
    assert(executor.thread(10, resumed));
    assert(resumed.state == GuestProcessSession::ThreadState::Ready);
    assert(resumed.context.x[0] == static_cast<uint32_t>(Result::Success));
    assert(readU32(memory, 0x1014) == 0);
    // Both the awakened waiter and the yielding dispatcher are runnable:
    // thread 10 was admitted by completion delivery, and thread 20 was
    // requeued at the tail after exhausting its slice budget.
    assert(scheduler.contains(10) && scheduler.contains(20));
    assert(scheduler.pendingCount() == 2);
    assert(runtime.queuedCompletionCount() == 0);

    // SignalEvent is manual-reset: clear the event after waking thread 10 so
    // the following cancellation test starts with an unsignaled object.
    assert(runtime.resetSignal(readHandle) == Result::Success);

    // CancelSynchronization accepts a thread handle, completes its active wait
    // once, writes the Cancelled result, and scheduler-pumps that completion.
    assert(executor.addThread(30));
    writeU32(memory, 0x1028, readHandle);
    GuestSvcContext cancelWait{};
    cancelWait.threadId = 30;
    cancelWait.x[0] = 0x1018;
    cancelWait.x[1] = 0x1028;
    cancelWait.x[2] = 1;
    cancelWait.x[3] = static_cast<uint64_t>(-1ll);
    result = dispatcher.dispatch(
        static_cast<uint32_t>(Svc::WaitSynchronization), cancelWait);
    assert(result.disposition == GuestSvcDisposition::Blocked);
    assert(executor.blockForWait(30));

    GuestProcessSyncRuntime::Handle targetThreadHandle = 0;
    assert(runtime.threadHandle(30, targetThreadHandle));
    GuestSvcContext cancel{};
    cancel.threadId = 20;
    cancel.x[0] = targetThreadHandle;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::CancelSynchronization), cancel);
    assert(cancel.x[0] == static_cast<uint32_t>(Result::Success));
    assert(runtime.queuedCompletionCount() == 1);

    const auto cancelPump = scheduler.runNextSliceWithServices(1);
    assert(cancelPump.disposition == GuestRoundRobinScheduler<
        SyncDispatchTestExecutor>::Disposition::SliceBudgetYield);
    assert(executor.thread(30, resumed));
    assert(resumed.state == GuestProcessSession::ThreadState::Ready);
    assert(resumed.context.x[0] == static_cast<uint32_t>(Result::Cancelled));
    assert(readU32(memory, 0x1018) == UINT32_MAX);
    assert(scheduler.contains(30));

    // Cancelling an already runnable thread records a pending cancellation.
    cancel.x[0] = targetThreadHandle;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::CancelSynchronization), cancel);
    assert(cancel.x[0] == static_cast<uint32_t>(Result::Success));
    writeU32(memory, 0x101C, 0xA5A5A5A5u);
    cancelWait.threadId = 30;
    cancelWait.x[0] = 0x101C;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(Svc::WaitSynchronization), cancelWait);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(cancelWait.x[0] == static_cast<uint32_t>(Result::Cancelled));
    // The kernel returns before publishing out_index for a cancellation
    // consumed at the start of WaitSynchronization.
    assert(readU32(memory, 0x101C) == 0xA5A5A5A5u);

    writeU32(memory, 0x102C, readHandle);
    writeU32(memory, 0x1034, 0x5A5A5A5Au);
    GuestSvcContext zeroTimeout{};
    zeroTimeout.threadId = 10;
    zeroTimeout.x[0] = 0x1034;
    zeroTimeout.x[1] = 0x102C;
    zeroTimeout.x[2] = 1;
    zeroTimeout.x[3] = 0;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::WaitSynchronization), zeroTimeout);
    assert(zeroTimeout.x[0] == static_cast<uint32_t>(Result::TimedOut));
    assert(readU32(memory, 0x1034) == 0x5A5A5A5Au);

    // A positive timeout completes later through the same scheduler bridge.
    assert(executor.addThread(40));
    writeU32(memory, 0x1044, readHandle);
    GuestSvcContext timedWait{};
    timedWait.threadId = 40;
    timedWait.x[0] = 0x1040;
    timedWait.x[1] = 0x1044;
    timedWait.x[2] = 1;
    timedWait.x[3] = 25;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(Svc::WaitSynchronization), timedWait);
    assert(result.disposition == GuestSvcDisposition::Blocked);
    assert(executor.blockForWait(40));
    runtime.advanceTime(25);
    const auto timeoutPump = scheduler.runNextSliceWithServices(1);
    assert(timeoutPump.disposition == GuestRoundRobinScheduler<
        SyncDispatchTestExecutor>::Disposition::SliceBudgetYield);
    assert(executor.thread(40, resumed));
    assert(resumed.state == GuestProcessSession::ThreadState::Ready);
    assert(resumed.context.x[0] == static_cast<uint32_t>(Result::TimedOut));
    assert(readU32(memory, 0x1040) == UINT32_MAX);
    assert(scheduler.contains(40));

    // Bad guest pointers and invalid handles fail with source-shaped results
    // before they can create a wait or leak a newly allocated event.
    const size_t handlesBeforeBadCreate = runtime.handleCount();
    GuestSvcContext badCreate{};
    badCreate.x[0] = 0x2000; // mapped read-only
    badCreate.x[1] = 0x2004;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::CreateEvent), badCreate);
    assert(badCreate.x[0] == static_cast<uint32_t>(Result::InvalidPointer));
    assert(runtime.handleCount() == handlesBeforeBadCreate);

    GuestSvcContext badOutput{};
    badOutput.threadId = 10;
    badOutput.x[0] = 0x3000;
    badOutput.x[1] = 0x1020;
    badOutput.x[2] = 1;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::WaitSynchronization), badOutput);
    assert(badOutput.x[0] == static_cast<uint32_t>(Result::InvalidPointer));

    GuestSvcContext badInput{};
    badInput.threadId = 10;
    badInput.x[0] = 0x1010;
    badInput.x[1] = 0x3000;
    badInput.x[2] = 1;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::WaitSynchronization), badInput);
    assert(badInput.x[0] == static_cast<uint32_t>(Result::InvalidPointer));

    GuestSvcContext invalidHandle{};
    invalidHandle.x[0] = 0xFFFFFFFFu;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::SignalEvent), invalidHandle);
    assert(invalidHandle.x[0] == static_cast<uint32_t>(Result::InvalidHandle));

    // CloseHandle removes both event endpoints independently; stale replays fail.
    GuestSvcContext close{};
    close.x[0] = writeHandle;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::CloseHandle), close);
    assert(close.x[0] == static_cast<uint32_t>(Result::Success));
    close.x[0] = readHandle;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::CloseHandle), close);
    assert(close.x[0] == static_cast<uint32_t>(Result::Success));
    close.x[0] = readHandle;
    dispatcher.dispatch(static_cast<uint32_t>(Svc::CloseHandle), close);
    assert(close.x[0] == static_cast<uint32_t>(Result::InvalidHandle));

    return 0;
}
