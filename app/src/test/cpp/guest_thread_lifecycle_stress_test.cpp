#include "guest_process_scheduler.h"
#include "guest_process_sync_runtime.h"
#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <memory>
#include <type_traits>
#include <utility>
#include <unordered_set>
#include <vector>

using namespace peanuts::cpu;
using namespace peanuts::runtime;

class LifecycleStressExecutor {
public:
    using ThreadRecord = GuestProcessSession::ThreadRecord;
    using Session = GuestProcessSession;
    enum class GuestThreadStartResult : uint8_t { Started, InvalidHandle, InvalidState };

    bool initialize() {
        auto memory = std::make_unique<MappedGuestAddressSpace>(4096);
        if (!memory->map(0x1000, 0x100,
                         GuestMemoryPermission::Read | GuestMemoryPermission::Write))
            return false;
        memory_ = memory.get();
        return session_.create(std::move(memory)) &&
               session_.beginLoading() && session_.finishLoading();
    }

    bool addThread(uint64_t id, Session::ThreadState initialState,
                   GuestProcessSyncRuntime::Handle& handle) {
        A64ThreadState context{};
        context.pc = 0x2000;
        context.sp = 0x3000;
        if (!session_.addThread(id, context, initialState)) return false;
        if (!syncRuntime_.registerThread(id, handle)) {
            const bool removed = initialState == Session::ThreadState::Initialized
                ? session_.removeInitializedThread(id)
                : session_.removeReadyThread(id);
            assert(removed);
            return false;
        }
        resources_.insert(id);
        return true;
    }

    GuestThreadStartResult startGuestThread(GuestProcessSyncRuntime::Handle handle) {
        uint64_t id = 0;
        if (!syncRuntime_.threadIdForHandle(handle, id))
            return GuestThreadStartResult::InvalidHandle;
        ThreadRecord record{};
        if (!session_.thread(id, record))
            return GuestThreadStartResult::InvalidState;
        if (record.state != Session::ThreadState::Initialized)
            return GuestThreadStartResult::InvalidState;
        return session_.startCreatedThread(id)
            ? GuestThreadStartResult::Started : GuestThreadStartResult::InvalidState;
    }

    bool blockWaiter(uint64_t id) {
        ThreadRecord record{};
        if (!session_.thread(id, record) ||
            record.state != Session::ThreadState::Ready) return false;
        record.context.pc = 0x2004;
        ExitRecord exit{};
        exit.kind = ExitKind::SupervisorCall;
        exit.svcNumber = 0x18;
        exit.guestPc = record.context.pc;
        return session_.blockReadyThread(id, record.context, exit);
    }

    Session::State state() const { return session_.state(); }
    bool thread(uint64_t id, ThreadRecord& out) const { return session_.thread(id, out); }
    std::vector<uint64_t> readyThreadIds() const { return session_.readyThreadIds(); }
    GuestAddressSpace* addressSpace() { return memory_; }
    GuestProcessSyncRuntime& syncRuntime() { return syncRuntime_; }

    // Match GuestProcessExecutor's bounded callbacks used by scheduler
    // completion delivery. The fixture is single-owner, so its backing session
    // and runtime are accessed directly while preserving the no-borrow contract.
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
        if (!memory_) return false;
        if constexpr (std::is_void<Return>::value) {
            std::forward<Callback>(callback)(*memory_);
            return true;
        } else {
            return static_cast<bool>(std::forward<Callback>(callback)(*memory_));
        }
    }
    size_t threadCount() const { return session_.threadCount(); }
    size_t liveThreadCount() const { return session_.liveThreadCount(); }
    size_t activeResourceCount() const { return resources_.size(); }

    bool resumeThread(uint64_t id) { return session_.resumeThread(id); }
    bool resumeThreadWithContext(uint64_t id, const A64ThreadState& context) {
        return session_.resumeThreadWithContext(id, context);
    }

    void setExplicitStopNext(bool value) { explicitStopNext_ = value; }

    ExitRecord runSlice(uint64_t id, uint64_t budget) {
        ExitRecord exit{};
        exit.kind = ExitKind::InvalidRequest;
        if (budget == 0 || !session_.startThread(id)) return exit;
        ThreadRecord record{};
        if (!session_.thread(id, record)) return exit;
        record.context.pc += 4;
        if (explicitStopNext_) {
            explicitStopNext_ = false;
            exit.kind = ExitKind::ExplicitStop;
            exit.guestPc = record.context.pc;
            if (!syncRuntime_.terminateThread(id)) {
                exit.kind = ExitKind::UnexpectedHalt;
                exit.guestPc = record.context.pc;
            }
            if (!session_.saveThreadExit(id, record.context, exit)) {
                exit.kind = ExitKind::UnexpectedHalt;
                session_.saveThreadExit(id, record.context, exit);
            } else {
                // Mirrors the production executor's explicit-stop cleanup.
                resources_.erase(id);
            }
            return exit;
        }
        exit.kind = ExitKind::SupervisorCall;
        exit.svcNumber = 0x0A;
        exit.guestPc = record.context.pc;
        if (!session_.saveThreadExit(id, record.context, exit)) {
            exit.kind = ExitKind::UnexpectedHalt;
            session_.saveThreadExit(id, record.context, exit);
        }
        return exit;
    }

    GuestSvcResult dispatchSvc(uint64_t id, const ExitRecord& exit) {
        if (exit.kind != ExitKind::SupervisorCall || exit.svcNumber != 0x0A)
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        ThreadRecord record{};
        if (session_.state() != Session::State::Ready ||
            !session_.thread(id, record) ||
            record.state != Session::ThreadState::Ready ||
            record.lastExit.kind != ExitKind::SupervisorCall ||
            record.lastExit.svcNumber != exit.svcNumber ||
            record.lastExit.guestPc != exit.guestPc)
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        if (!session_.terminateThread(id) || !syncRuntime_.terminateThread(id))
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        resources_.erase(id);
        return {GuestSvcDisposition::ThreadExit, exit.svcNumber};
    }

    bool reapExitedThread(uint64_t id) {
        ThreadRecord record{};
        if (!session_.thread(id, record) ||
            record.state != Session::ThreadState::Exited)
            return false;
        resources_.erase(id);
        return session_.removeExitedThread(id);
    }

private:
    Session session_;
    GuestProcessSyncRuntime syncRuntime_;
    MappedGuestAddressSpace* memory_ = nullptr;
    std::unordered_set<uint64_t> resources_;
    bool explicitStopNext_ = false;
};

static uint32_t readU32(GuestAddressSpace& memory, uint64_t address) {
    std::array<uint8_t, 4> bytes{};
    assert(memory.read(address, bytes.data(), bytes.size()));
    return static_cast<uint32_t>(bytes[0]) |
           (static_cast<uint32_t>(bytes[1]) << 8u) |
           (static_cast<uint32_t>(bytes[2]) << 16u) |
           (static_cast<uint32_t>(bytes[3]) << 24u);
}

int main() {
    using Scheduler = GuestRoundRobinScheduler<LifecycleStressExecutor>;
    using Disposition = Scheduler::Disposition;
    using StartResult = LifecycleStressExecutor::GuestThreadStartResult;
    using ThreadState = GuestProcessSession::ThreadState;

    LifecycleStressExecutor executor;
    assert(executor.initialize());

    // The scheduler fixture must preserve production scoped-memory semantics:
    // a failed guest-memory operation cannot be reported as a successful scope.
    uint8_t mappedProbe = 0;
    assert(executor.withAddressSpace([&](GuestAddressSpace& memory) {
        return memory.read(0x1000, &mappedProbe, sizeof(mappedProbe));
    }));
    assert(!executor.withAddressSpace([](GuestAddressSpace& memory) {
        const uint8_t value = 0x5A;
        return memory.write(0x2000, &value, sizeof(value));
    }));
    bool scopedCallbackRan = false;
    assert(executor.withAddressSpace([&](GuestAddressSpace&) {
        scopedCallbackRan = true;
    }));
    assert(scopedCallbackRan);

    Scheduler scheduler(executor);

    // A target thread's waitable sync object must survive session-record reaping.
    GuestProcessSyncRuntime::Handle waiterHandle = 0;
    GuestProcessSyncRuntime::Handle targetHandle = 0;
    assert(executor.addThread(9000, ThreadState::Ready, waiterHandle));
    assert(executor.addThread(100, ThreadState::Initialized, targetHandle));
    assert(executor.blockWaiter(9000));
    assert(executor.syncRuntime().waitSynchronization(
        9000, {targetHandle}, 0x1000, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);

    assert(executor.startGuestThread(targetHandle) == StartResult::Started);
    assert(executor.startGuestThread(targetHandle) == StartResult::InvalidState);
    assert(scheduler.enqueueReadyThread(100));
    auto step = scheduler.runNextSliceWithServices(1);
    assert(step.disposition == Disposition::ThreadExited);
    assert(step.serviceDisposition == GuestSvcDisposition::ThreadExit);
    LifecycleStressExecutor::ThreadRecord exitedTarget{};
    assert(!executor.thread(100, exitedTarget));
    assert(executor.threadCount() == 1 && executor.liveThreadCount() == 1);
    assert(executor.activeResourceCount() == 1);

    // The completed wait is delivered after the target record has been reaped.
    LifecycleStressExecutor::ThreadRecord waiter{};
    assert(executor.thread(9000, waiter));
    assert(waiter.state == ThreadState::Ready);
    assert(waiter.context.x[0] == static_cast<uint32_t>(GuestSyncSvcAbi::Result::Success));
    assert(readU32(*executor.addressSpace(), 0x1000) == 0);
    assert(scheduler.contains(9000) && scheduler.pendingCount() == 1);
    assert(executor.syncRuntime().queuedCompletionCount() == 0);

    uint64_t resolvedTargetId = 0;
    assert(executor.syncRuntime().threadIdForHandle(targetHandle, resolvedTargetId));
    assert(resolvedTargetId == 100);
    std::shared_ptr<GuestThreadSyncObject> targetObject;
    assert(executor.syncRuntime().handleTable().getThread(targetHandle, targetObject) ==
           GuestProcessHandleTable::Result::Success);
    assert(targetObject->isSignaled());
    assert(executor.startGuestThread(targetHandle) == StartResult::InvalidState);

    step = scheduler.runNextSliceWithServices(1);
    assert(step.disposition == Disposition::ThreadExited);
    assert(!executor.thread(9000, waiter));
    assert(executor.threadCount() == 0 && executor.liveThreadCount() == 0);
    assert(executor.activeResourceCount() == 0);
    assert(scheduler.pendingCount() == 0);

    assert(executor.syncRuntime().closeHandle(targetHandle));
    assert(executor.syncRuntime().closeHandle(waiterHandle));
    assert(!executor.syncRuntime().threadIdForHandle(targetHandle, resolvedTargetId));
    assert(executor.syncRuntime().handleCount() == 0);

    // Backend ExplicitStop must signal the same waitable object and drain its
    // completion at the scheduler boundary even when no runnable thread remains.
    GuestProcessSyncRuntime::Handle explicitWaiterHandle = 0;
    GuestProcessSyncRuntime::Handle explicitTargetHandle = 0;
    assert(executor.addThread(9001, ThreadState::Ready, explicitWaiterHandle));
    assert(executor.addThread(101, ThreadState::Initialized, explicitTargetHandle));
    assert(executor.blockWaiter(9001));
    assert(executor.syncRuntime().waitSynchronization(
        9001, {explicitTargetHandle}, 0x1004, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(executor.startGuestThread(explicitTargetHandle) == StartResult::Started);
    assert(scheduler.enqueueReadyThread(101));
    executor.setExplicitStopNext(true);
    step = scheduler.runNextSliceWithServices(1);
    assert(step.disposition == Disposition::ThreadExited);
    assert(!executor.thread(101, exitedTarget));
    assert(executor.thread(9001, waiter));
    assert(waiter.state == ThreadState::Ready);
    assert(waiter.context.x[0] == static_cast<uint32_t>(GuestSyncSvcAbi::Result::Success));
    assert(readU32(*executor.addressSpace(), 0x1004) == 0);
    assert(scheduler.contains(9001) && scheduler.pendingCount() == 1);
    assert(executor.syncRuntime().queuedCompletionCount() == 0);
    assert(executor.startGuestThread(explicitTargetHandle) == StartResult::InvalidState);
    step = scheduler.runNextSliceWithServices(1);
    assert(step.disposition == Disposition::ThreadExited);
    assert(!executor.thread(9001, waiter));
    assert(executor.threadCount() == 0 && executor.liveThreadCount() == 0);
    assert(executor.activeResourceCount() == 0);
    assert(scheduler.pendingCount() == 0);
    assert(executor.syncRuntime().closeHandle(explicitTargetHandle));
    assert(executor.syncRuntime().closeHandle(explicitWaiterHandle));
    assert(executor.syncRuntime().handleCount() == 0);

    // Repeated create/start/exit/reap cycles must not accumulate session records,
    // scheduler entries, simulated execution resources, or process handles.
    constexpr uint64_t kCycles = 256;
    for (uint64_t i = 0; i < kCycles; ++i) {
        const uint64_t id = 1000 + i;
        GuestProcessSyncRuntime::Handle handle = 0;
        assert(executor.addThread(id, ThreadState::Initialized, handle));
        assert(executor.startGuestThread(handle) == StartResult::Started);
        assert(!scheduler.contains(id));
        assert(scheduler.enqueueReadyThread(id));

        if ((i & 1u) == 0) {
            step = scheduler.runNextSliceWithServices(1);
        } else {
            executor.setExplicitStopNext(true);
            step = scheduler.runNextSlice(1);
        }
        assert(step.disposition == Disposition::ThreadExited);
        LifecycleStressExecutor::ThreadRecord record{};
        assert(!executor.thread(id, record));
        assert(executor.threadCount() == 0);
        assert(executor.liveThreadCount() == 0);
        assert(executor.activeResourceCount() == 0);
        assert(scheduler.pendingCount() == 0);
        assert(!scheduler.enqueueReadyThread(id));

        assert(executor.syncRuntime().threadIdForHandle(handle, resolvedTargetId));
        assert(resolvedTargetId == id);
        std::shared_ptr<GuestThreadSyncObject> exitedObject;
        assert(executor.syncRuntime().handleTable().getThread(handle, exitedObject) ==
               GuestProcessHandleTable::Result::Success);
        assert(exitedObject->isSignaled());
        assert(executor.syncRuntime().closeHandle(handle));
        assert(!executor.syncRuntime().threadIdForHandle(handle, resolvedTargetId));
        assert(executor.syncRuntime().handleCount() == 0);
    }

    return 0;
}
