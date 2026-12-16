#include "guest_process_scheduler.h"
#include "guest_process_executor.h"
#include "guest_process_sync_runtime.h"
#include "mapped_guest_address_space.h"

#include <array>
#include <atomic>
#include <cassert>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <memory>
#include <mutex>
#include <thread>
#include <type_traits>
#include <utility>
#include <unordered_set>
#include <vector>

using namespace peanuts::cpu;
using namespace peanuts::runtime;

class FaultInjectingExecutorAddressSpace final : public GuestAddressSpace {
public:
    struct ReleaseTelemetry {
        size_t attempts = 0;
        size_t injectedFailures = 0;
    };

    explicit FaultInjectingExecutorAddressSpace(
        std::shared_ptr<ReleaseTelemetry> telemetry,
        bool useInfiniteBranchCode = false,
        bool useThreadExitWaitSvcCode = false)
        : memory_(std::make_unique<MappedGuestAddressSpace>()),
          telemetry_(std::move(telemetry)),
          useInfiniteBranchCode_(useInfiniteBranchCode),
          useThreadExitWaitSvcCode_(useThreadExitWaitSvcCode) {}

    bool initialize() {
        bool codeMapped = false;
        if (useThreadExitWaitSvcCode_) {
            // Production SVC integration fixture:
            //   0x1000: SVC #0x0A (ExitThread)
            //   0x1100: SVC #0x18 (WaitSynchronization)
            //   0x1104: B . (safe post-wakeup continuation)
            //   0x1120: SVC #0x19 (CancelSynchronization)
            //   0x1124: B . (safe post-cancel continuation)
            std::array<uint8_t, 0x1000> code{};
            code[0] = 0x41; code[1] = 0x01; code[2] = 0x00; code[3] = 0xD4;
            code[0x100] = 0x01; code[0x101] = 0x03;
            code[0x102] = 0x00; code[0x103] = 0xD4;
            code[0x104] = 0x00; code[0x105] = 0x00;
            code[0x106] = 0x00; code[0x107] = 0x14;
            code[0x120] = 0x21; code[0x121] = 0x03;
            code[0x122] = 0x00; code[0x123] = 0xD4;
            code[0x124] = 0x00; code[0x125] = 0x00;
            code[0x126] = 0x00; code[0x127] = 0x14;
            codeMapped = memory_->map(
                0x1000, code.size(),
                GuestMemoryPermission::Read | GuestMemoryPermission::Execute,
                code.data());
        } else if (useInfiniteBranchCode_) {
            // A64 B . (0x14000000), repeated across one executable page.
            // This gives the production JIT a stable, non-faulting workload
            // for bounded scheduler slices without depending on host timing.
            std::array<uint8_t, 0x1000> code{};
            for (size_t offset = 3; offset < code.size(); offset += 4)
                code[offset] = 0x14;
            codeMapped = memory_->map(
                0x1000, code.size(),
                GuestMemoryPermission::Read | GuestMemoryPermission::Execute,
                code.data());
        } else {
            const uint8_t code[4] = {0x1F, 0x20, 0x03, 0xD5}; // A64 NOP
            codeMapped = memory_->map(
                0x1000, sizeof(code),
                GuestMemoryPermission::Read | GuestMemoryPermission::Execute,
                code);
        }
        return codeMapped &&
               memory_->map(
                   0x2000, 0x10000,
                   GuestMemoryPermission::Read | GuestMemoryPermission::Write);
    }

    bool read(uint64_t address, uint8_t* destination, size_t size) override {
        return memory_->read(address, destination, size);
    }
    bool write(uint64_t address, const uint8_t* source, size_t size) override {
        return memory_->write(address, source, size);
    }
    bool validateWrite(uint64_t address, size_t size) const override {
        return memory_->validateWrite(address, size);
    }
    GuestCompareWriteResult compareWrite(
        uint64_t address, const uint8_t* expected,
        const uint8_t* desired, size_t size) override {
        return memory_->compareWrite(address, expected, desired, size);
    }
    bool fetchCode(uint64_t address, uint32_t& instruction) override {
        return memory_->fetchCode(address, instruction);
    }
    bool allocateThreadLocalRegion(uint64_t& outAddress) override {
        return memory_->allocateThreadLocalRegion(outAddress);
    }
    bool releaseThreadLocalRegion(uint64_t address) override {
        ++telemetry_->attempts;
        if (injectedFailuresRemaining_ != 0) {
            --injectedFailuresRemaining_;
            ++telemetry_->injectedFailures;
            return false;
        }
        return memory_->releaseThreadLocalRegion(address);
    }
    uint64_t lifecycleIdentity() const override {
        return memory_->lifecycleIdentity();
    }
    uint64_t lifecycleGeneration() const override {
        return memory_->lifecycleGeneration();
    }

    void failNextTlsReleases(size_t count) {
        injectedFailuresRemaining_ = count;
    }
    size_t mappingCount() const { return memory_->mappingCount(); }

private:
    std::unique_ptr<MappedGuestAddressSpace> memory_;
    std::shared_ptr<ReleaseTelemetry> telemetry_;
    size_t injectedFailuresRemaining_ = 0;
    bool useInfiniteBranchCode_ = false;
    bool useThreadExitWaitSvcCode_ = false;
};

static size_t productionHandleCount(GuestProcessExecutor& executor) {
    return executor.withSyncRuntime(
        [](GuestProcessSyncRuntime& runtime) { return runtime.handleCount(); });
}

static bool closeProductionHandle(
    GuestProcessExecutor& executor, GuestProcessSyncRuntime::Handle handle) {
    return executor.withSyncRuntime(
        [handle](GuestProcessSyncRuntime& runtime) {
            return runtime.closeHandle(handle);
        });
}

static bool initializeProductionExecutor(
    GuestProcessExecutor& executor,
    std::unique_ptr<FaultInjectingExecutorAddressSpace> memory) {
    return memory && memory->initialize() &&
           executor.create(std::move(memory)) &&
           executor.beginLoading() && executor.finishLoading();
}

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
        if (!memory_) return false;
        std::forward<Callback>(callback)(*memory_);
        return true;
    }
    size_t threadCount() const { return session_.threadCount(); }
    size_t liveThreadCount() const { return session_.liveThreadCount(); }
    size_t activeResourceCount() const { return resources_.size(); }
    const std::vector<uint64_t>& executionOrder() const { return executionOrder_; }

    bool resumeThread(uint64_t id) {
        if (resumeFailuresRemaining_ != 0) {
            --resumeFailuresRemaining_;
            return false;
        }
        return session_.resumeThread(id);
    }
    bool resumeThreadWithContext(uint64_t id, const A64ThreadState& context) {
        return session_.resumeThreadWithContext(id, context);
    }

    void rejectNextResumeForTest(size_t count = 1) {
        resumeFailuresRemaining_ = count;
    }
    void failNextReapAttemptsForTest(size_t count = 1) {
        reapFailuresRemaining_ = count;
    }
    bool terminateThread(uint64_t id) { return session_.terminateThread(id); }
    uint64_t lifecycleGeneration() const { return session_.lifecycleGeneration(); }

    // Mirrors the production executor's resource teardown ordering: retire
    // thread-side/runtime resources before destroying the owned address space.
    void reset() {
        resources_.clear();
        syncRuntime_.reset();
        memory_ = nullptr;
        explicitStopNext_ = false;
        resumeFailuresRemaining_ = 0;
        reapFailuresRemaining_ = 0;
        session_.reset();
    }

    void setExplicitStopNext(bool value) { explicitStopNext_ = value; }

    ExitRecord runSlice(uint64_t id, uint64_t budget) {
        ExitRecord exit{};
        exit.kind = ExitKind::InvalidRequest;
        if (budget == 0 || !session_.startThread(id)) return exit;
        executionOrder_.push_back(id);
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
        if (reapFailuresRemaining_ != 0) {
            --reapFailuresRemaining_;
            return false;
        }
        resources_.erase(id);
        return session_.removeExitedThread(id);
    }

private:
    Session session_;
    GuestProcessSyncRuntime syncRuntime_;
    MappedGuestAddressSpace* memory_ = nullptr;
    std::unordered_set<uint64_t> resources_;
    std::vector<uint64_t> executionOrder_;
    bool explicitStopNext_ = false;
    size_t resumeFailuresRemaining_ = 0;
    size_t reapFailuresRemaining_ = 0;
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

    // Phase 1.59: repeat full session teardown/recreation while the same
    // scheduler instance retains mixed ready, deferred-wake and reap work.
    // Reuse the same numeric guest IDs on every new session to expose stale
    // ticket, handle, synchronization and simulated thread-resource leakage.
    {
        constexpr uint64_t kRestartCycles = 96;
        constexpr uint64_t kRestartThreadA = 0x15900;
        constexpr uint64_t kRestartThreadB = 0x15901;
        constexpr uint64_t kRestartThreadC = 0x15902;
        constexpr uint64_t kRestartMutex = 0x15910;
        constexpr uint64_t kRestartOwner = 0x15911;

        CooperativeSyncDomain processSync;
        auto auditEmptyQueues = [&]() {
            assert(scheduler.pendingCount() == 0);
            assert(scheduler.pendingReapCount() == 0);
            assert(scheduler.pendingSyncWakeCount() == 0);
            assert(scheduler.readyQueueEntryCountForTesting() == 0);
            assert(scheduler.pendingSyncWakeQueueEntryCountForTesting() == 0);
            assert(scheduler.queueInvariantReportForTesting().ok());
        };

        for (uint64_t cycle = 0; cycle < kRestartCycles; ++cycle) {
            GuestProcessSyncRuntime::Handle oldHandles[3]{};
            const uint64_t generationBefore = executor.lifecycleGeneration();

            // Build a real mixed scheduler backlog in this process generation.
            assert(executor.addThread(kRestartThreadA, ThreadState::Ready, oldHandles[0]));
            assert(executor.addThread(kRestartThreadB, ThreadState::Ready, oldHandles[1]));
            assert(executor.addThread(kRestartThreadC, ThreadState::Ready, oldHandles[2]));
            assert(scheduler.enqueueReadyThread(kRestartThreadA));
            assert(scheduler.enqueueReadyThread(kRestartThreadB));
            assert(scheduler.enqueueReadyThread(kRestartThreadC));

            assert(executor.blockWaiter(kRestartThreadA));
            scheduler.eraseReadyThread(kRestartThreadA);
            assert(processSync.lockMutex(kRestartMutex, kRestartOwner) ==
                   CooperativeSyncDomain::LockResult::Acquired);
            assert(processSync.lockMutex(kRestartMutex, kRestartThreadA) ==
                   CooperativeSyncDomain::LockResult::Blocked);
            executor.rejectNextResumeForTest();
            assert(scheduler.unlockMutexAndWake(
                processSync, kRestartMutex, kRestartOwner));
            assert(scheduler.pendingSyncWakeCount() == 1);

            executor.failNextReapAttemptsForTest();
            assert(scheduler.terminateThreadWithSync(processSync, kRestartThreadB));
            assert(scheduler.pendingReapCount() == 1);
            assert(scheduler.pendingCount() == 1);
            assert(scheduler.contains(kRestartThreadC));
            assert(executor.threadCount() == 3);
            assert(executor.liveThreadCount() == 2);
            assert(executor.activeResourceCount() == 3);
            assert(executor.syncRuntime().handleCount() == 3);
            assert(scheduler.queueInvariantReportForTesting().ok());

            const size_t executionCountBeforeReset = executor.executionOrder().size();

            // Teardown invalidates guest address space, process handles and
            // executor-owned thread resources before a new session is created.
            executor.reset();
            assert(executor.lifecycleGeneration() != generationBefore);
            assert(executor.state() == GuestProcessSession::State::Empty);
            assert(executor.addressSpace() == nullptr);
            assert(executor.threadCount() == 0);
            assert(executor.liveThreadCount() == 0);
            assert(executor.activeResourceCount() == 0);
            assert(executor.syncRuntime().handleCount() == 0);
            assert(!executor.syncRuntime().threadIdForHandle(
                oldHandles[0], resolvedTargetId));
            assert(!executor.syncRuntime().threadIdForHandle(
                oldHandles[1], resolvedTargetId));
            assert(!executor.syncRuntime().threadIdForHandle(
                oldHandles[2], resolvedTargetId));

            // Observe the reset without supplying the caller-owned sync domain.
            // This must leave its old mutex state pending for a later sync-aware API.
            step = scheduler.runNextSlice(1);
            assert(step.disposition == Disposition::ProcessNotReady);
            assert(executor.executionOrder().size() == executionCountBeforeReset);
            assert(processSync.mutexOwner(kRestartMutex) == kRestartThreadA);
            auditEmptyQueues();

            // Recreate a process with the exact same guest IDs while the reset
            // marker is still pending. A delayed old wake must not enqueue the
            // new thread that happens to reuse the same numeric ID.
            assert(executor.initialize());
            assert(executor.lifecycleGeneration() != generationBefore);
            GuestProcessSyncRuntime::Handle newHandles[3]{};
            assert(executor.addThread(kRestartThreadA, ThreadState::Ready, newHandles[0]));
            assert(executor.addThread(kRestartThreadB, ThreadState::Ready, newHandles[1]));
            assert(executor.addThread(kRestartThreadC, ThreadState::Ready, newHandles[2]));
            assert(executor.threadCount() == 3);
            assert(executor.liveThreadCount() == 3);
            assert(executor.activeResourceCount() == 3);
            assert(executor.syncRuntime().handleCount() == 3);
            assert(executor.executionOrder().size() == executionCountBeforeReset);

            assert(!scheduler.wakeFromSyncDomain(
                processSync, CooperativeSyncDomain::WakeResult{true, kRestartThreadA}));
            assert(!scheduler.contains(kRestartThreadA));
            assert(scheduler.pendingCount() == 0);
            assert(processSync.mutexOwner(kRestartMutex) == kRestartThreadA);

            // A no-op/invalid-budget call must not consume the pending sync reset.
            assert(scheduler.enqueueReadyThread(kRestartThreadC));
            step = scheduler.runNextSlice(0);
            assert(step.disposition == Disposition::InvalidBudget);
            assert(processSync.mutexOwner(kRestartMutex) == kRestartThreadA);

            // The sync-aware boundary receives the pending reset even though
            // generation observation already happened in earlier API calls.
            step = scheduler.runNextSliceWithServices(1, &processSync);
            assert(step.disposition == Disposition::ThreadExited);
            assert(step.threadId == kRestartThreadC);
            assert(processSync.mutexOwner(kRestartMutex) == 0);
            assert(scheduler.contains(kRestartThreadA));
            assert(scheduler.contains(kRestartThreadB));
            const std::array<uint64_t, 2> remainingIds{{
                kRestartThreadA, kRestartThreadB
            }};
            for (const uint64_t id : remainingIds) {
                step = scheduler.runNextSliceWithServices(1, &processSync);
                assert(step.disposition == Disposition::ThreadExited);
                assert(step.threadId == id);
                LifecycleStressExecutor::ThreadRecord newRecord{};
                assert(!executor.thread(id, newRecord));
            }
            assert(executor.threadCount() == 0);
            assert(executor.liveThreadCount() == 0);
            assert(executor.activeResourceCount() == 0);
            assert(executor.syncRuntime().handleCount() == 3);
            assert(scheduler.pendingCount() == 0);
            assert(scheduler.pendingReapCount() == 0);
            assert(scheduler.pendingSyncWakeCount() == 0);
            assert(scheduler.readyQueueEntryCountForTesting() == 0);
            for (const auto handle : newHandles)
                assert(executor.syncRuntime().closeHandle(handle));
            assert(executor.syncRuntime().handleCount() == 0);
            assert(scheduler.queueInvariantReportForTesting().ok());
        }
    }

    // Phase 1.60: exercise the production GuestProcessExecutor, including
    // real Dynarmic adapter construction, processor-slot ownership, guest TLR
    // allocation/release, process handles, and exclusive-monitor teardown.
    {
        auto processManager = std::make_shared<GuestProcessManager>();
        GuestProcessExecutor productionExecutor(processManager);
        auto telemetry = std::make_shared<
            FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
        auto memory = std::make_unique<FaultInjectingExecutorAddressSpace>(telemetry);
        auto* memoryView = memory.get();
        assert(initializeProductionExecutor(productionExecutor, std::move(memory)));
        assert(productionExecutor.state() == GuestProcessSession::State::Ready);
        assert(productionExecutor.processId() != 0);
        assert(productionExecutor.addressSpaceOwnerProcessId() ==
               productionExecutor.processId());
        assert(productionExecutor.hasAddressSpace());
        assert(productionExecutor.hasExclusiveMonitor());
        assert(processManager->processCount() == 1);
        const size_t baselineMappings = memoryView->mappingCount();
        assert(baselineMappings == 2);

        // Fill the actual 64-slot processor pool with production Dynarmic
        // adapters and per-thread TLS. The next create must fail atomically.
        constexpr size_t kProductionAdapterCount = 12;
        constexpr uint64_t kProductionThreadBase = 0x60000;
        std::vector<uint64_t> productionIds;
        std::vector<GuestProcessSyncRuntime::Handle> productionHandles;
        productionIds.reserve(kProductionAdapterCount + 1);
        productionHandles.reserve(kProductionAdapterCount + 1);
        A64ThreadState productionContext{};
        productionContext.pc = 0x1000;
        productionContext.sp = 0xC000;

        for (size_t i = 0; i < kProductionAdapterCount; ++i) {
            const uint64_t id = kProductionThreadBase + i;
            assert(productionExecutor.addThread(id, productionContext));
            GuestProcessSyncRuntime::Handle handle = 0;
            assert(productionExecutor.guestThreadHandle(id, handle));
            assert(handle != 0);
            productionIds.push_back(id);
            productionHandles.push_back(handle);

            GuestProcessExecutor::ThreadRecord record{};
            assert(productionExecutor.thread(id, record));
            assert(record.state == GuestProcessSession::ThreadState::Ready);
            assert(record.context.tpidrroEl0 != 0);
            if ((i & 7u) == 7u) {
                assert(productionExecutor.activeAdapterCount() == i + 1);
                assert(productionExecutor.activeProcessorSlotCount() == i + 1);
                assert(productionExecutor.threadLocalRegionCount() == i + 1);
            }
        }
        assert(productionExecutor.hasGuestThreadCapacity());
        // Duplicate IDs fail before adapter/TLS allocation and do not disturb
        // any existing processor slot, adapter or sync handle.
        assert(!productionExecutor.addThread(productionIds.front(), productionContext));
        assert(productionExecutor.threadCount() == kProductionAdapterCount);
        assert(productionExecutor.activeAdapterCount() == kProductionAdapterCount);
        assert(productionExecutor.activeProcessorSlotCount() == kProductionAdapterCount);
        assert(productionExecutor.threadLocalRegionCount() == kProductionAdapterCount);
        assert(productionHandleCount(productionExecutor) == kProductionAdapterCount);

        // Inject one real TLR release failure. Production termination must
        // retire its adapter and processor slot but retain the TLS retry record.
        memoryView->failNextTlsReleases(1);
        const uint64_t failedReleaseThread = productionIds.front();
        assert(productionExecutor.terminateThread(failedReleaseThread));
        GuestProcessExecutor::ThreadRecord exitedRecord{};
        assert(productionExecutor.thread(failedReleaseThread, exitedRecord));
        assert(exitedRecord.state == GuestProcessSession::ThreadState::Exited);
        assert(productionExecutor.activeAdapterCount() == kProductionAdapterCount - 1);
        assert(productionExecutor.activeProcessorSlotCount() == kProductionAdapterCount - 1);
        assert(productionExecutor.threadLocalRegionCount() == kProductionAdapterCount);

        // A later production thread-creation path retries that failed TLS
        // release before allocating its own region. Then reap removes the old
        // session record without touching the replacement's adapter/slot.
        constexpr uint64_t kReplacementThread = 0x70000;
        assert(productionExecutor.addThread(kReplacementThread, productionContext));
        GuestProcessSyncRuntime::Handle replacementHandle = 0;
        assert(productionExecutor.guestThreadHandle(kReplacementThread, replacementHandle));
        productionIds.push_back(kReplacementThread);
        productionHandles.push_back(replacementHandle);
        assert(productionExecutor.threadLocalRegionCount() == kProductionAdapterCount);
        assert(productionExecutor.activeAdapterCount() == kProductionAdapterCount);
        assert(productionExecutor.activeProcessorSlotCount() == kProductionAdapterCount);
        assert(telemetry->injectedFailures == 1);
        assert(telemetry->attempts == 2);
        assert(productionExecutor.reapExitedThread(failedReleaseThread));
        assert(!productionExecutor.thread(failedReleaseThread, exitedRecord));
        assert(closeProductionHandle(productionExecutor, productionHandles.front()));

        // Retire every remaining live thread through the production API,
        // reclaim its session record, and close its independently waitable handle.
        for (size_t i = 1; i < productionIds.size(); ++i) {
            const uint64_t id = productionIds[i];
            assert(productionExecutor.terminateThread(id));
            assert(productionExecutor.reapExitedThread(id));
            assert(closeProductionHandle(productionExecutor, productionHandles[i]));
        }
        assert(productionExecutor.threadCount() == 0);
        assert(productionExecutor.liveThreadCount() == 0);
        assert(productionExecutor.activeAdapterCount() == 0);
        assert(productionExecutor.activeProcessorSlotCount() == 0);
        assert(productionExecutor.threadLocalRegionCount() == 0);
        assert(productionExecutor.pendingSvcDispatchGuardCount() == 0);
        assert(productionHandleCount(productionExecutor) == 0);
        assert(productionExecutor.hasExclusiveMonitor());
        assert(memoryView->mappingCount() == baselineMappings);
        assert(productionExecutor.state() == GuestProcessSession::State::Ready);
        assert(processManager->processCount() == 1);

        // Repeated real executor reset/recreate cycles. Odd cycles use the
        // terminal-stop path; even cycles reset while live adapters still exist.
        // One failed TLR release per cycle exercises whole-address-space fallback.
        constexpr size_t kProductionRestartCycles = 16;
        constexpr size_t kLiveThreadsPerRestart = 8;
        for (size_t cycle = 0; cycle < kProductionRestartCycles; ++cycle) {
            productionExecutor.reset();
            assert(productionExecutor.state() == GuestProcessSession::State::Empty);
            assert(!productionExecutor.hasAddressSpace());
            assert(!productionExecutor.hasExclusiveMonitor());
            assert(productionExecutor.processId() == 0);
            assert(productionExecutor.threadCount() == 0);
            assert(productionExecutor.activeAdapterCount() == 0);
            assert(productionExecutor.activeProcessorSlotCount() == 0);
            assert(productionExecutor.threadLocalRegionCount() == 0);
            assert(productionExecutor.pendingSvcDispatchGuardCount() == 0);
            assert(productionHandleCount(productionExecutor) == 0);
            assert(processManager->processCount() == 0);

            auto cycleTelemetry = std::make_shared<
                FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
            auto cycleMemory =
                std::make_unique<FaultInjectingExecutorAddressSpace>(cycleTelemetry);
            auto* cycleMemoryView = cycleMemory.get();
            assert(initializeProductionExecutor(productionExecutor, std::move(cycleMemory)));
            const uint64_t cycleProcessId = productionExecutor.processId();
            assert(cycleProcessId != 0);
            assert(productionExecutor.hasExclusiveMonitor());
            assert(productionExecutor.addressSpaceOwnerProcessId() == cycleProcessId);

            for (size_t i = 0; i < kLiveThreadsPerRestart; ++i) {
                const uint64_t id = 0x80000 + cycle * 0x100 + i;
                assert(productionExecutor.addThread(id, productionContext));
            }
            assert(productionExecutor.threadCount() == kLiveThreadsPerRestart);
            assert(productionExecutor.liveThreadCount() == kLiveThreadsPerRestart);
            assert(productionExecutor.activeAdapterCount() == kLiveThreadsPerRestart);
            assert(productionExecutor.activeProcessorSlotCount() == kLiveThreadsPerRestart);
            assert(productionExecutor.threadLocalRegionCount() == kLiveThreadsPerRestart);
            assert(productionHandleCount(productionExecutor) == kLiveThreadsPerRestart);
            assert(cycleMemoryView->mappingCount() > 2);

            // Force one TLR release to fail. Reset/stop must destroy the owning
            // address space and clear the last retry record only after that owner dies.
            cycleMemoryView->failNextTlsReleases(1);
            if ((cycle & 1u) == 0) {
                productionExecutor.reset();
            } else {
                assert(productionExecutor.requestStop());
                assert(productionExecutor.state() == GuestProcessSession::State::Stopped);
                assert(!productionExecutor.hasAddressSpace());
                assert(!productionExecutor.hasExclusiveMonitor());
                assert(productionExecutor.activeAdapterCount() == 0);
                assert(productionExecutor.activeProcessorSlotCount() == 0);
                assert(productionExecutor.threadLocalRegionCount() == 0);
                // Process termination signals the child objects but does not
                // silently close guest-visible thread handles. Reset owns that
                // final handle-table reclamation boundary.
                assert(productionHandleCount(productionExecutor) == kLiveThreadsPerRestart);
                // The manager's terminal process record remains until reset
                // releases the move-only ownership token.
                assert(processManager->processCount() == 1);
                productionExecutor.reset();
            }

            assert(cycleTelemetry->injectedFailures == 1);
            assert(cycleTelemetry->attempts == kLiveThreadsPerRestart);
            assert(productionExecutor.state() == GuestProcessSession::State::Empty);
            assert(!productionExecutor.hasAddressSpace());
            assert(!productionExecutor.hasExclusiveMonitor());
            assert(productionExecutor.processId() == 0);
            assert(productionExecutor.threadCount() == 0);
            assert(productionExecutor.liveThreadCount() == 0);
            assert(productionExecutor.activeAdapterCount() == 0);
            assert(productionExecutor.activeProcessorSlotCount() == 0);
            assert(productionExecutor.threadLocalRegionCount() == 0);
            assert(productionExecutor.pendingSvcDispatchGuardCount() == 0);
            assert(productionHandleCount(productionExecutor) == 0);
            assert(processManager->processCount() == 0);
        }
    }


    // Phase 1.61: call the production executor concurrently from independent
    // host threads while another caller repeatedly resets and recreates it.
    // Public executor entry points must serialize access to JITs, TLS, handles
    // and the address space; readers use only the bounded accessors.
    {
        auto processManager = std::make_shared<GuestProcessManager>();
        GuestProcessExecutor concurrentExecutor(processManager);
        auto initialTelemetry = std::make_shared<
            FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
        auto initialMemory =
            std::make_unique<FaultInjectingExecutorAddressSpace>(initialTelemetry);
        assert(initializeProductionExecutor(
            concurrentExecutor, std::move(initialMemory)));

        std::atomic<bool> startWorkers{false};
        std::atomic<size_t> readerOperations{0};
        std::atomic<size_t> writerOperations{0};
        std::atomic<size_t> successfulAdds{0};
        std::atomic<size_t> readFailures{0};
        // Let at least one writer complete addThread before reset churn starts.
        // Otherwise a fast resetter can keep the executor empty for every
        // writer attempt and make the success-path assertion scheduler-flaky.
        std::mutex resetStartMutex;
        std::condition_variable resetStartCondition;
        bool resetStartAllowed = false;
        bool resetStartTimedOut = false;

        constexpr size_t kReaderCount = 3;
        constexpr size_t kReaderIterations = 3000;
        constexpr size_t kWriterCount = 4;
        constexpr size_t kWriterIterations = 32;
        constexpr size_t kRestartCycles = 24;
        A64ThreadState context{};
        context.pc = 0x1000;
        context.sp = 0xC000;

        std::vector<std::thread> readers;
        readers.reserve(kReaderCount);
        for (size_t reader = 0; reader < kReaderCount; ++reader) {
            readers.emplace_back([&]() {
                while (!startWorkers.load(std::memory_order_acquire))
                    std::this_thread::yield();
                for (size_t i = 0; i < kReaderIterations; ++i) {
                    (void)concurrentExecutor.state();
                    (void)concurrentExecutor.processId();
                    (void)concurrentExecutor.threadCount();
                    (void)concurrentExecutor.liveThreadCount();
                    (void)concurrentExecutor.hasAddressSpace();
                    (void)concurrentExecutor.hasExclusiveMonitor();
                    (void)concurrentExecutor.activeAdapterCount();
                    (void)concurrentExecutor.activeProcessorSlotCount();
                    (void)concurrentExecutor.threadLocalRegionCount();
                    (void)concurrentExecutor.pendingSvcDispatchGuardCount();
                    (void)concurrentExecutor.withSyncRuntime(
                        [](GuestProcessSyncRuntime& runtime) {
                            return runtime.handleCount();
                        });

                    bool readable = false;
                    const bool hasAddressSpace =
                        concurrentExecutor.withAddressSpace(
                            [&](GuestAddressSpace& memory) {
                                uint8_t value = 0;
                                readable = memory.read(0x2000, &value, sizeof(value));
                            });
                    if (hasAddressSpace && !readable)
                        readFailures.fetch_add(1, std::memory_order_relaxed);
                    readerOperations.fetch_add(1, std::memory_order_relaxed);
                }
            });
        }

        std::vector<std::thread> writers;
        writers.reserve(kWriterCount);
        for (size_t writer = 0; writer < kWriterCount; ++writer) {
            writers.emplace_back([&, writer]() {
                while (!startWorkers.load(std::memory_order_acquire))
                    std::this_thread::yield();
                for (size_t i = 0; i < kWriterIterations; ++i) {
                    const uint64_t id = 0x90000 +
                        static_cast<uint64_t>(writer) * 0x1000 +
                        static_cast<uint64_t>(i);
                    if (concurrentExecutor.addThread(id, context)) {
                        const size_t previousSuccesses =
                            successfulAdds.fetch_add(1, std::memory_order_relaxed);
                        if (previousSuccesses == 0) {
                            {
                                std::lock_guard<std::mutex> lock(resetStartMutex);
                                resetStartAllowed = true;
                            }
                            resetStartCondition.notify_one();
                        }
                        GuestProcessSyncRuntime::Handle handle = 0;
                        if (concurrentExecutor.guestThreadHandle(id, handle)) {
                            (void)concurrentExecutor.terminateThread(id);
                            (void)concurrentExecutor.reapExitedThread(id);
                            (void)concurrentExecutor.withSyncRuntime(
                                [handle](GuestProcessSyncRuntime& runtime) {
                                    return runtime.closeHandle(handle);
                                });
                        }
                    }
                    writerOperations.fetch_add(1, std::memory_order_relaxed);
                }
            });
        }

        std::thread resetter([&]() {
            while (!startWorkers.load(std::memory_order_acquire))
                std::this_thread::yield();
            {
                std::unique_lock<std::mutex> lock(resetStartMutex);
                resetStartTimedOut = !resetStartCondition.wait_for(
                    lock, std::chrono::seconds(5), [&] { return resetStartAllowed; });
            }
            for (size_t cycle = 0; cycle < kRestartCycles; ++cycle) {
                concurrentExecutor.reset();
                auto telemetry = std::make_shared<
                    FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
                auto memory = std::make_unique<FaultInjectingExecutorAddressSpace>(
                    telemetry);
                assert(initializeProductionExecutor(
                    concurrentExecutor, std::move(memory)));
                std::this_thread::yield();
            }
        });

        startWorkers.store(true, std::memory_order_release);
        for (auto& reader : readers) reader.join();
        for (auto& writer : writers) writer.join();
        resetter.join();

        assert(readerOperations == kReaderCount * kReaderIterations);
        assert(writerOperations == kWriterCount * kWriterIterations);
        assert(!resetStartTimedOut);
        assert(successfulAdds != 0);
        assert(readFailures == 0);

        concurrentExecutor.reset();
        assert(concurrentExecutor.state() == GuestProcessSession::State::Empty);
        assert(!concurrentExecutor.hasAddressSpace());
        assert(!concurrentExecutor.hasExclusiveMonitor());
        assert(concurrentExecutor.threadCount() == 0);
        assert(concurrentExecutor.liveThreadCount() == 0);
        assert(concurrentExecutor.activeAdapterCount() == 0);
        assert(concurrentExecutor.activeProcessorSlotCount() == 0);
        assert(concurrentExecutor.threadLocalRegionCount() == 0);
        assert(concurrentExecutor.pendingSvcDispatchGuardCount() == 0);
        assert(productionHandleCount(concurrentExecutor) == 0);
        assert(processManager->processCount() == 0);
    }


    // Phase 1.62: stress independent production executors that share one
    // process manager. Numeric guest thread IDs intentionally overlap across
    // processes; PIDs, address spaces, TLS mappings and handle tables must not.
    {
        constexpr size_t kExecutorCount = 4;
        constexpr size_t kLifecycleCycles = 10;
        constexpr size_t kThreadsPerProcess = 4;
        constexpr uint64_t kSharedGuestThreadBase = 0xA6200;

        auto sharedManager = std::make_shared<GuestProcessManager>();
        std::vector<std::unique_ptr<GuestProcessExecutor>> executors;
        executors.reserve(kExecutorCount);
        A64ThreadState context{};
        context.pc = 0x1000;
        context.sp = 0xC000;

        std::unordered_set<uint64_t> initialPids;
        std::unordered_set<uint64_t> initialAddressSpaces;
        for (size_t i = 0; i < kExecutorCount; ++i) {
            auto executor = std::make_unique<GuestProcessExecutor>(sharedManager);
            auto memoryTelemetry = std::make_shared<
                FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
            auto memory = std::make_unique<FaultInjectingExecutorAddressSpace>(
                memoryTelemetry);
            assert(initializeProductionExecutor(*executor, std::move(memory)));

            const uint64_t pid = executor->processId();
            assert(pid != 0);
            assert(executor->addressSpaceOwnerProcessId() == pid);
            assert(initialPids.insert(pid).second);
            uint64_t addressSpaceIdentity = 0;
            assert(executor->withAddressSpace([&](GuestAddressSpace& addressSpace) {
                addressSpaceIdentity = addressSpace.lifecycleIdentity();
            }));
            assert(addressSpaceIdentity != 0);
            assert(initialAddressSpaces.insert(addressSpaceIdentity).second);
            executors.push_back(std::move(executor));
        }
        assert(sharedManager->processCount() == kExecutorCount);

        // A handle created in process zero must not resolve in any other
        // process before those independent handle tables create their own entries.
        GuestProcessSyncRuntime::Handle isolatedHandle = 0;
        assert(executors[0]->addThread(kSharedGuestThreadBase, context));
        assert(executors[0]->guestThreadHandle(kSharedGuestThreadBase, isolatedHandle));
        assert(isolatedHandle != 0);
        for (size_t i = 1; i < kExecutorCount; ++i) {
            const bool resolved = executors[i]->withSyncRuntime(
                [isolatedHandle](GuestProcessSyncRuntime& runtime) {
                    uint64_t threadId = 0;
                    return runtime.threadIdForHandle(isolatedHandle, threadId);
                });
            assert(!resolved);
            assert(productionHandleCount(*executors[i]) == 0);
        }

        // Equal virtual addresses belong to different address-space instances.
        // A write by one guest process must remain invisible to its peers.
        constexpr uint64_t kIsolationAddress = 0x2400;
        const uint32_t processZeroMarker = 0xA1620001u;
        const uint8_t markerBytes[4] = {
            static_cast<uint8_t>(processZeroMarker),
            static_cast<uint8_t>(processZeroMarker >> 8u),
            static_cast<uint8_t>(processZeroMarker >> 16u),
            static_cast<uint8_t>(processZeroMarker >> 24u),
        };
        bool markerWriteSucceeded = false;
        assert(executors[0]->withAddressSpace([&](GuestAddressSpace& memory) {
            markerWriteSucceeded = memory.write(
                kIsolationAddress, markerBytes, sizeof(markerBytes));
        }));
        assert(markerWriteSucceeded);
        for (size_t i = 1; i < kExecutorCount; ++i) {
            uint32_t observed = 0xFFFFFFFFu;
            assert(executors[i]->withAddressSpace([&](GuestAddressSpace& memory) {
                observed = readU32(memory, kIsolationAddress);
            }));
            assert(observed == 0);
        }

        assert(executors[0]->terminateThread(kSharedGuestThreadBase));
        assert(executors[0]->reapExitedThread(kSharedGuestThreadBase));
        assert(closeProductionHandle(*executors[0], isolatedHandle));
        assert(productionHandleCount(*executors[0]) == 0);

        std::mutex identityMutex;
        std::unordered_set<uint64_t> observedPids;
        std::unordered_set<uint64_t> observedAddressSpaces;
        std::atomic<size_t> successfulProcessCycles{0};
        std::atomic<size_t> successfulThreadCreates{0};
        std::atomic<size_t> successfulThreadRetirements{0};
        std::atomic<bool> duplicatePidObserved{false};
        std::atomic<bool> duplicateAddressSpaceObserved{false};
        std::atomic<size_t> isolationReadFailures{0};
        std::atomic<bool> startWorkers{false};

        std::vector<std::thread> workers;
        workers.reserve(kExecutorCount);
        for (size_t workerIndex = 0; workerIndex < kExecutorCount; ++workerIndex) {
            workers.emplace_back([&, workerIndex]() {
                GuestProcessExecutor& executor = *executors[workerIndex];
                while (!startWorkers.load(std::memory_order_acquire))
                    std::this_thread::yield();

                for (size_t cycle = 0; cycle < kLifecycleCycles; ++cycle) {
                    executor.reset();
                    auto telemetry = std::make_shared<
                        FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
                    auto memory = std::make_unique<FaultInjectingExecutorAddressSpace>(
                        telemetry);
                    assert(initializeProductionExecutor(executor, std::move(memory)));

                    const uint64_t pid = executor.processId();
                    assert(pid != 0);
                    assert(executor.addressSpaceOwnerProcessId() == pid);
                    GuestProcessManager::State managerState{};
                    assert(sharedManager->processState(pid, managerState));
                    assert(managerState == GuestProcessManager::State::Running);

                    uint64_t addressSpaceIdentity = 0;
                    assert(executor.withAddressSpace([&](GuestAddressSpace& addressSpace) {
                        addressSpaceIdentity = addressSpace.lifecycleIdentity();
                    }));
                    assert(addressSpaceIdentity != 0);
                    {
                        std::lock_guard<std::mutex> lock(identityMutex);
                        if (!observedPids.insert(pid).second)
                            duplicatePidObserved.store(true, std::memory_order_relaxed);
                        if (!observedAddressSpaces.insert(addressSpaceIdentity).second)
                            duplicateAddressSpaceObserved.store(
                                true, std::memory_order_relaxed);
                    }

                    GuestProcessSyncRuntime::Handle handles[kThreadsPerProcess]{};
                    for (size_t threadIndex = 0;
                         threadIndex < kThreadsPerProcess; ++threadIndex) {
                        // The same guest IDs are legal in every process because
                        // all thread/session/handle state is process-local.
                        const uint64_t threadId =
                            kSharedGuestThreadBase + static_cast<uint64_t>(threadIndex);
                        assert(executor.addThread(threadId, context));
                        assert(executor.guestThreadHandle(threadId, handles[threadIndex]));
                        assert(handles[threadIndex] != 0);

                        GuestProcessExecutor::ThreadRecord record{};
                        assert(executor.thread(threadId, record));
                        assert(record.context.tpidrroEl0 != 0);
                        uint32_t tlsHandle = 0;
                        assert(executor.withAddressSpace([&](GuestAddressSpace& addressSpace) {
                            tlsHandle = readU32(
                                addressSpace,
                                record.context.tpidrroEl0 +
                                    GuestThreadLocalRegionLayout::ThreadHandleOffset);
                        }));
                        assert(tlsHandle == handles[threadIndex]);
                        successfulThreadCreates.fetch_add(1, std::memory_order_relaxed);
                    }

                    assert(executor.threadCount() == kThreadsPerProcess);
                    assert(executor.liveThreadCount() == kThreadsPerProcess);
                    assert(executor.activeAdapterCount() == kThreadsPerProcess);
                    assert(executor.activeProcessorSlotCount() == kThreadsPerProcess);
                    assert(executor.threadLocalRegionCount() == kThreadsPerProcess);
                    assert(productionHandleCount(executor) == kThreadsPerProcess);

                    for (size_t threadIndex = 0;
                         threadIndex < kThreadsPerProcess; ++threadIndex) {
                        const uint64_t threadId =
                            kSharedGuestThreadBase + static_cast<uint64_t>(threadIndex);
                        assert(executor.terminateThread(threadId));
                        assert(executor.reapExitedThread(threadId));
                        assert(executor.withSyncRuntime(
                            [handle = handles[threadIndex]](
                                GuestProcessSyncRuntime& runtime) {
                                return runtime.closeHandle(handle);
                            }));
                        successfulThreadRetirements.fetch_add(
                            1, std::memory_order_relaxed);
                    }

                    assert(executor.threadCount() == 0);
                    assert(executor.liveThreadCount() == 0);
                    assert(executor.activeAdapterCount() == 0);
                    assert(executor.activeProcessorSlotCount() == 0);
                    assert(executor.threadLocalRegionCount() == 0);
                    assert(productionHandleCount(executor) == 0);

                    assert(executor.requestStop());
                    assert(executor.state() == GuestProcessSession::State::Stopped);
                    assert(!executor.hasAddressSpace());
                    assert(!executor.hasExclusiveMonitor());
                    GuestProcessManager::State terminalState{};
                    assert(sharedManager->processState(pid, terminalState));
                    assert(terminalState == GuestProcessManager::State::Exited);
                    executor.reset();
                    assert(executor.state() == GuestProcessSession::State::Empty);
                    assert(sharedManager->processCount() <= kExecutorCount - 1);
                    successfulProcessCycles.fetch_add(1, std::memory_order_relaxed);
                }
            });
        }

        startWorkers.store(true, std::memory_order_release);
        for (auto& worker : workers) worker.join();

        assert(successfulProcessCycles == kExecutorCount * kLifecycleCycles);
        assert(successfulThreadCreates ==
               kExecutorCount * kLifecycleCycles * kThreadsPerProcess);
        assert(successfulThreadRetirements ==
               kExecutorCount * kLifecycleCycles * kThreadsPerProcess);
        assert(!duplicatePidObserved.load(std::memory_order_relaxed));
        assert(!duplicateAddressSpaceObserved.load(std::memory_order_relaxed));
        assert(isolationReadFailures == 0);
        assert(observedPids.size() == kExecutorCount * kLifecycleCycles);
        assert(observedAddressSpaces.size() == kExecutorCount * kLifecycleCycles);
        assert(sharedManager->processCount() == 0);

        for (auto& executor : executors) {
            assert(executor->state() == GuestProcessSession::State::Empty);
            assert(executor->threadCount() == 0);
            assert(executor->activeAdapterCount() == 0);
            assert(executor->activeProcessorSlotCount() == 0);
            assert(executor->threadLocalRegionCount() == 0);
            assert(productionHandleCount(*executor) == 0);
        }
    }


    // Phase 1.63: exercise round-robin scheduling against real production
    // Dynarmic adapters rather than the synthetic lifecycle test executor.
    // Each guest executes A64 B . under a bounded instruction budget, making
    // fairness and saved-context checks deterministic and independent of time.
    {
        constexpr size_t kScheduledThreads = 4;
        constexpr size_t kRoundsPerThread = 256;
        constexpr uint64_t kThreadBase = 0xA6300;
        constexpr uint64_t kSliceBudget = 32;

        auto manager = std::make_shared<GuestProcessManager>();
        GuestProcessExecutor productionExecutor(manager);
        auto telemetry = std::make_shared<
            FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
        auto memory = std::make_unique<FaultInjectingExecutorAddressSpace>(
            telemetry, true);
        assert(initializeProductionExecutor(
            productionExecutor, std::move(memory)));

        using ProductionScheduler = GuestRoundRobinScheduler<GuestProcessExecutor>;
        using ProductionDisposition = ProductionScheduler::Disposition;
        ProductionScheduler scheduler(productionExecutor);

        A64ThreadState contexts[kScheduledThreads]{};
        uint64_t tlsAddresses[kScheduledThreads]{};
        GuestProcessSyncRuntime::Handle handles[kScheduledThreads]{};
        size_t schedules[kScheduledThreads]{};

        for (size_t i = 0; i < kScheduledThreads; ++i) {
            const uint64_t id = kThreadBase + i;
            contexts[i].pc = 0x1000;
            contexts[i].sp = 0xC000 - static_cast<uint64_t>(i) * 0x100;
            contexts[i].x[0] = 0x63000000u + static_cast<uint64_t>(i);
            contexts[i].x[19] = 0xA6300000u + static_cast<uint64_t>(i);
            assert(productionExecutor.addThread(id, contexts[i]));
            assert(productionExecutor.guestThreadHandle(id, handles[i]));
            assert(handles[i] != 0);

            GuestProcessExecutor::ThreadRecord record{};
            assert(productionExecutor.thread(id, record));
            tlsAddresses[i] = record.context.tpidrroEl0;
            assert(tlsAddresses[i] != 0);
            assert(scheduler.enqueueReadyThread(id));
        }

        assert(productionExecutor.threadCount() == kScheduledThreads);
        assert(productionExecutor.activeAdapterCount() == kScheduledThreads);
        assert(productionExecutor.activeProcessorSlotCount() == kScheduledThreads);
        assert(productionExecutor.threadLocalRegionCount() == kScheduledThreads);
        assert(scheduler.pendingCount() == kScheduledThreads);
        assert(scheduler.queueInvariantReportForTesting().ok());

        for (size_t turn = 0; turn < kScheduledThreads * kRoundsPerThread; ++turn) {
            const size_t expectedIndex = turn % kScheduledThreads;
            const uint64_t expectedId = kThreadBase + expectedIndex;
            const auto step = scheduler.runNextSlice(kSliceBudget);
            assert(step.disposition == ProductionDisposition::SliceBudgetYield);
            assert(step.threadId == expectedId);
            assert(step.requeued);
            ++schedules[expectedIndex];

            assert(productionExecutor.state() == GuestProcessSession::State::Ready);
            GuestProcessExecutor::ThreadRecord record{};
            assert(productionExecutor.thread(expectedId, record));
            assert(record.state == GuestProcessSession::ThreadState::Ready);
            assert(record.context.pc == 0x1000);
            assert(record.context.sp == contexts[expectedIndex].sp);
            assert(record.context.x[0] == contexts[expectedIndex].x[0]);
            assert(record.context.x[19] == contexts[expectedIndex].x[19]);
            assert(record.context.tpidrroEl0 == tlsAddresses[expectedIndex]);
            assert(scheduler.pendingCount() == kScheduledThreads);
            assert(scheduler.queueInvariantReportForTesting().ok());
        }

        for (size_t i = 0; i < kScheduledThreads; ++i)
            assert(schedules[i] == kRoundsPerThread);

        // Remove every runnable ticket before retiring its production thread.
        // The queue's tombstones must drain without running a retired adapter.
        for (size_t i = 0; i < kScheduledThreads; ++i) {
            const uint64_t id = kThreadBase + i;
            scheduler.eraseReadyThread(id);
            assert(productionExecutor.terminateThread(id));
            assert(productionExecutor.reapExitedThread(id));
            assert(closeProductionHandle(productionExecutor, handles[i]));
        }
        assert(scheduler.pendingCount() == 0);
        assert(scheduler.readyQueueEntryCountForTesting() == kScheduledThreads);
        assert(scheduler.queueInvariantReportForTesting().ok());
        const auto drained = scheduler.runNextSlice(kSliceBudget);
        assert(drained.disposition == ProductionDisposition::Idle);
        assert(scheduler.pendingCount() == 0);
        assert(scheduler.readyQueueEntryCountForTesting() == 0);
        assert(scheduler.queueInvariantReportForTesting().ok());

        assert(productionExecutor.threadCount() == 0);
        assert(productionExecutor.liveThreadCount() == 0);
        assert(productionExecutor.activeAdapterCount() == 0);
        assert(productionExecutor.activeProcessorSlotCount() == 0);
        assert(productionExecutor.threadLocalRegionCount() == 0);
        assert(productionHandleCount(productionExecutor) == 0);
        assert(manager->processCount() == 1);

        productionExecutor.reset();
        assert(productionExecutor.state() == GuestProcessSession::State::Empty);
        assert(!productionExecutor.hasAddressSpace());
        assert(!productionExecutor.hasExclusiveMonitor());
        assert(manager->processCount() == 0);
    }





    // Phase 1.64: drive verified WaitSynchronization and ExitThread SVCs
    // through real production Dynarmic adapters, the executor's SVC registry,
    // the scheduler's block/wake path, completion delivery and resource reap.
    // Each cycle begins with a waiter blocked on a target thread handle. The
    // target exits through SVC #0x0A, which must wake the waiter from its real
    // SVC #0x18 wait; the waiter then resumes at its post-SVC continuation.
    {
        constexpr size_t kCycles = 96;
        constexpr uint64_t kThreadBase = 0x164000;
        constexpr uint64_t kGuestDataBase = 0x3000;

        auto manager = std::make_shared<GuestProcessManager>();
        GuestProcessExecutor productionExecutor(manager);
        auto telemetry = std::make_shared<
            FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
        auto memory = std::make_unique<FaultInjectingExecutorAddressSpace>(
            telemetry, false, true);
        assert(initializeProductionExecutor(
            productionExecutor, std::move(memory)));

        using ProductionScheduler = GuestRoundRobinScheduler<GuestProcessExecutor>;
        using ProductionDisposition = ProductionScheduler::Disposition;
        ProductionScheduler scheduler(productionExecutor);

        auto completionCount = [&]() {
            return productionExecutor.withSyncRuntime(
                [](GuestProcessSyncRuntime& runtime) {
                    return runtime.queuedCompletionCount();
                });
        };

        for (size_t cycle = 0; cycle < kCycles; ++cycle) {
            const uint64_t targetId = kThreadBase + cycle * 2;
            const uint64_t waiterId = targetId + 1;
            const uint64_t outIndexAddress = kGuestDataBase + cycle * 0x10;
            const uint64_t handlesAddress = outIndexAddress + 8;

            A64ThreadState targetContext{};
            targetContext.pc = 0x1000;
            targetContext.sp = 0xB000;

            A64ThreadState waiterContext{};
            waiterContext.pc = 0x1100;
            waiterContext.sp = 0xA000;
            waiterContext.x[0] = outIndexAddress;
            waiterContext.x[1] = handlesAddress;
            waiterContext.x[2] = 1;
            waiterContext.x[3] = UINT64_MAX; // Infinite wait.

            GuestProcessSyncRuntime::Handle targetHandle = 0;
            GuestProcessSyncRuntime::Handle waiterHandle = 0;
            assert(productionExecutor.addThread(targetId, targetContext));
            assert(productionExecutor.addThread(waiterId, waiterContext));
            assert(productionExecutor.guestThreadHandle(targetId, targetHandle));
            assert(productionExecutor.guestThreadHandle(waiterId, waiterHandle));
            assert(targetHandle != 0 && waiterHandle != 0);

            const std::array<uint8_t, 4> handleBytes{{
                static_cast<uint8_t>(targetHandle),
                static_cast<uint8_t>(targetHandle >> 8u),
                static_cast<uint8_t>(targetHandle >> 16u),
                static_cast<uint8_t>(targetHandle >> 24u),
            }};
            const std::array<uint8_t, 4> sentinelIndex{{0xFF, 0xFF, 0xFF, 0xFF}};
            bool dataWritten = false;
            assert(productionExecutor.withAddressSpace(
                [&](GuestAddressSpace& guestMemory) {
                    const bool indexOk = guestMemory.write(
                        outIndexAddress, sentinelIndex.data(), sentinelIndex.size());
                    const bool handleOk = guestMemory.write(
                        handlesAddress, handleBytes.data(), handleBytes.size());
                    dataWritten = indexOk && handleOk;
                }));
            assert(dataWritten);

            assert(scheduler.enqueueReadyThread(waiterId));
            assert(scheduler.enqueueReadyThread(targetId));
            assert(scheduler.pendingCount() == 2);
            assert(scheduler.queueInvariantReportForTesting().ok());

            auto step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::ThreadBlocked);
            assert(step.threadId == waiterId);
            assert(step.serviceDisposition == GuestSvcDisposition::Blocked);
            GuestProcessExecutor::ThreadRecord waiterRecord{};
            GuestProcessExecutor::ThreadRecord targetRecord{};
            assert(productionExecutor.thread(waiterId, waiterRecord));
            assert(waiterRecord.state == GuestProcessSession::ThreadState::Blocked);
            assert(productionExecutor.thread(targetId, targetRecord));
            assert(targetRecord.state == GuestProcessSession::ThreadState::Ready);
            assert(scheduler.pendingCount() == 1);
            assert(productionExecutor.pendingSvcDispatchGuardCount() == 1);
            assert(completionCount() == 0);

            // The target's actual A64 SVC #0x0A must signal its process-owned
            // thread object and cause the already-blocked waiter to complete.
            step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::ThreadExited);
            assert(step.threadId == targetId);
            assert(step.serviceDisposition == GuestSvcDisposition::ThreadExit);
            assert(!productionExecutor.thread(targetId, targetRecord));
            assert(productionExecutor.thread(waiterId, waiterRecord));
            assert(waiterRecord.state == GuestProcessSession::ThreadState::Ready);
            assert(waiterRecord.context.x[0] ==
                   static_cast<uint32_t>(GuestSyncSvcAbi::Result::Success));
            assert(scheduler.contains(waiterId));
            assert(scheduler.pendingCount() == 1);
            assert(productionExecutor.pendingSvcDispatchGuardCount() == 1);
            assert(completionCount() == 0);

            uint32_t deliveredIndex = UINT32_MAX;
            bool indexRead = false;
            assert(productionExecutor.withAddressSpace(
                [&](GuestAddressSpace& guestMemory) {
                    std::array<uint8_t, 4> bytes{};
                    indexRead = guestMemory.read(
                        outIndexAddress, bytes.data(), bytes.size());
                    if (indexRead) {
                        deliveredIndex =
                            static_cast<uint32_t>(bytes[0]) |
                            (static_cast<uint32_t>(bytes[1]) << 8u) |
                            (static_cast<uint32_t>(bytes[2]) << 16u) |
                            (static_cast<uint32_t>(bytes[3]) << 24u);
                    }
                }));
            assert(indexRead);
            assert(deliveredIndex == 0);

            // A bounded slice after wake proves the saved SVC context is
            // consumable and does not replay the blocking SVC indefinitely.
            step = scheduler.runNextSliceWithServices(32);
            assert(step.disposition == ProductionDisposition::SliceBudgetYield);
            assert(step.threadId == waiterId);
            assert(step.requeued);
            assert(productionExecutor.thread(waiterId, waiterRecord));
            assert(waiterRecord.state == GuestProcessSession::ThreadState::Ready);
            assert(waiterRecord.context.pc == 0x1104);
            assert(waiterRecord.context.x[0] ==
                   static_cast<uint32_t>(GuestSyncSvcAbi::Result::Success));
            assert(productionExecutor.pendingSvcDispatchGuardCount() == 0);
            assert(scheduler.pendingCount() == 1);
            assert(scheduler.queueInvariantReportForTesting().ok());

            uint64_t resolvedTargetId = 0;
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    return runtime.threadIdForHandle(targetHandle, resolvedTargetId);
                }));
            assert(resolvedTargetId == targetId);

            // Retire the resumed waiter, close both waitable handles, and
            // drain its stale ready-queue ticket on every cycle.
            scheduler.eraseReadyThread(waiterId);
            assert(productionExecutor.terminateThread(waiterId));
            assert(productionExecutor.reapExitedThread(waiterId));
            assert(closeProductionHandle(productionExecutor, targetHandle));
            assert(closeProductionHandle(productionExecutor, waiterHandle));
            assert(productionHandleCount(productionExecutor) == 0);
            assert(scheduler.pendingCount() == 0);
            assert(scheduler.queueInvariantReportForTesting().ok());

            step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::Idle);
            assert(scheduler.pendingCount() == 0);
            assert(scheduler.readyQueueEntryCountForTesting() == 0);
            assert(scheduler.pendingSyncWakeCount() == 0);
            assert(scheduler.queueInvariantReportForTesting().ok());
            assert(productionExecutor.threadCount() == 0);
            assert(productionExecutor.liveThreadCount() == 0);
            assert(productionExecutor.activeAdapterCount() == 0);
            assert(productionExecutor.activeProcessorSlotCount() == 0);
            assert(productionExecutor.threadLocalRegionCount() == 0);
            assert(productionHandleCount(productionExecutor) == 0);
            assert(completionCount() == 0);
        }

        assert(manager->processCount() == 1);
        productionExecutor.reset();
        assert(productionExecutor.state() == GuestProcessSession::State::Empty);
        assert(!productionExecutor.hasAddressSpace());
        assert(!productionExecutor.hasExclusiveMonitor());
        assert(manager->processCount() == 0);
    }


    // Phase 1.65: one terminal thread signal must fan out to every guest
    // waiter registered on the same waitable thread object. Exercise the
    // production SVC dispatcher, intrusive waiter links, completion queue,
    // scheduler admission and resumed guest contexts across repeated cycles.
    {
        constexpr size_t kCycles = 64;
        constexpr size_t kWaitersPerCycle = 3;
        constexpr uint64_t kThreadBase = 0x165000;
        constexpr uint64_t kGuestDataBase = 0x5000;

        auto manager = std::make_shared<GuestProcessManager>();
        GuestProcessExecutor productionExecutor(manager);
        auto telemetry = std::make_shared<
            FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
        auto memory = std::make_unique<FaultInjectingExecutorAddressSpace>(
            telemetry, false, true);
        assert(initializeProductionExecutor(
            productionExecutor, std::move(memory)));

        using ProductionScheduler = GuestRoundRobinScheduler<GuestProcessExecutor>;
        using ProductionDisposition = ProductionScheduler::Disposition;
        ProductionScheduler scheduler(productionExecutor);

        for (size_t cycle = 0; cycle < kCycles; ++cycle) {
            const uint64_t targetId = kThreadBase + cycle * 8;
            const uint64_t targetOutAddress = kGuestDataBase + cycle * 0x80;
            GuestProcessSyncRuntime::Handle targetHandle = 0;
            assert(productionExecutor.addThread(
                targetId, [] { A64ThreadState s{}; s.pc=0x1000; s.sp=0xB000; return s; }()));
            assert(productionExecutor.guestThreadHandle(targetId, targetHandle));
            assert(targetHandle != 0);

            std::array<uint64_t, kWaitersPerCycle> waiterIds{};
            std::array<GuestProcessSyncRuntime::Handle, kWaitersPerCycle> waiterHandles{};
            for (size_t i = 0; i < kWaitersPerCycle; ++i) {
                waiterIds[i] = targetId + i + 1;
                waiterHandles[i] = 0;
                A64ThreadState context{};
                context.pc = 0x1100;
                context.sp = 0xA000 - i * 0x100;
                context.x[0] = targetOutAddress + i * 0x10;
                context.x[1] = targetOutAddress + 0x40 + i * 0x10;
                context.x[2] = 1;
                context.x[3] = UINT64_MAX;
                assert(productionExecutor.addThread(waiterIds[i], context));
                assert(productionExecutor.guestThreadHandle(
                    waiterIds[i], waiterHandles[i]));
                assert(waiterHandles[i] != 0);
                const std::array<uint8_t,4> handleBytes{{
                    static_cast<uint8_t>(targetHandle),
                    static_cast<uint8_t>(targetHandle >> 8u),
                    static_cast<uint8_t>(targetHandle >> 16u),
                    static_cast<uint8_t>(targetHandle >> 24u)}};
                const std::array<uint8_t,4> sentinel{{0xFF,0xFF,0xFF,0xFF}};
                bool written = false;
                assert(productionExecutor.withAddressSpace(
                    [&](GuestAddressSpace& guestMemory) {
                        written = guestMemory.write(
                            context.x[0], sentinel.data(), sentinel.size()) &&
                            guestMemory.write(
                            context.x[1], handleBytes.data(), handleBytes.size());
                    }));
                assert(written);
                assert(scheduler.enqueueReadyThread(waiterIds[i]));
            }
            assert(scheduler.enqueueReadyThread(targetId));
            assert(scheduler.pendingCount() == kWaitersPerCycle + 1);

            // Every waiter independently enters the production SVC #0x18
            // path and registers a link on the same target thread object.
            for (size_t i = 0; i < kWaitersPerCycle; ++i) {
                const auto step = scheduler.runNextSliceWithServices(1);
                assert(step.disposition == ProductionDisposition::ThreadBlocked);
                assert(step.threadId == waiterIds[i]);
                assert(step.serviceDisposition == GuestSvcDisposition::Blocked);
                GuestProcessExecutor::ThreadRecord record{};
                assert(productionExecutor.thread(waiterIds[i], record));
                assert(record.state == GuestProcessSession::ThreadState::Blocked);
            }
            assert(scheduler.pendingCount() == 1);
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == kWaitersPerCycle &&
                           runtime.waiterLinkCountForTesting(targetHandle) ==
                               kWaitersPerCycle &&
                           runtime.queuedCompletionCount() == 0;
                }));

            // Target exits through its real SVC #0x0A. All three waiters
            // must be completed exactly once and admitted to the ready queue.
            auto step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::ThreadExited);
            assert(step.threadId == targetId);
            assert(step.serviceDisposition == GuestSvcDisposition::ThreadExit);
            assert(scheduler.pendingCount() == kWaitersPerCycle);
            assert(scheduler.queueInvariantReportForTesting().ok());

            for (size_t i = 0; i < kWaitersPerCycle; ++i) {
                GuestProcessExecutor::ThreadRecord record{};
                assert(productionExecutor.thread(waiterIds[i], record));
                assert(record.state == GuestProcessSession::ThreadState::Ready);
                assert(record.context.x[0] ==
                    static_cast<uint32_t>(GuestSyncSvcAbi::Result::Success));
                uint32_t index = UINT32_MAX;
                bool read = false;
                assert(productionExecutor.withAddressSpace(
                    [&](GuestAddressSpace& guestMemory) {
                        std::array<uint8_t,4> bytes{};
                        read = guestMemory.read(
                            targetOutAddress + i * 0x10, bytes.data(), bytes.size());
                        if (read) index = static_cast<uint32_t>(bytes[0]) |
                            (static_cast<uint32_t>(bytes[1]) << 8u) |
                            (static_cast<uint32_t>(bytes[2]) << 16u) |
                            (static_cast<uint32_t>(bytes[3]) << 24u);
                    }));
                assert(read && index == 0);
            }

            // Each resumed waiter must advance beyond the blocking SVC and
            // remain independently runnable before teardown.
            for (size_t i = 0; i < kWaitersPerCycle; ++i) {
                step = scheduler.runNextSliceWithServices(32);
                assert(step.disposition == ProductionDisposition::SliceBudgetYield);
                assert(step.threadId == waiterIds[i]);
                assert(step.requeued);
                GuestProcessExecutor::ThreadRecord record{};
                assert(productionExecutor.thread(waiterIds[i], record));
                assert(record.state == GuestProcessSession::ThreadState::Ready);
                assert(record.context.pc == 0x1104);
            }

            for (size_t i = 0; i < kWaitersPerCycle; ++i) {
                scheduler.eraseReadyThread(waiterIds[i]);
                assert(productionExecutor.terminateThread(waiterIds[i]));
                assert(productionExecutor.reapExitedThread(waiterIds[i]));
                assert(closeProductionHandle(productionExecutor, waiterHandles[i]));
            }
            assert(closeProductionHandle(productionExecutor, targetHandle));
            assert(scheduler.pendingCount() == 0);
            assert(scheduler.queueInvariantReportForTesting().ok());
            step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::Idle);
            assert(scheduler.readyQueueEntryCountForTesting() == 0);
            assert(scheduler.pendingSyncWakeCount() == 0);
            assert(productionExecutor.threadCount() == 0);
            assert(productionExecutor.liveThreadCount() == 0);
            assert(productionExecutor.activeAdapterCount() == 0);
            assert(productionExecutor.activeProcessorSlotCount() == 0);
            assert(productionExecutor.threadLocalRegionCount() == 0);
            assert(productionHandleCount(productionExecutor) == 0);
            assert(productionExecutor.withSyncRuntime(
                [](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 0 &&
                           runtime.queuedCompletionCount() == 0;
                }));
        }

        assert(manager->processCount() == 1);
        productionExecutor.reset();
        assert(manager->processCount() == 0);
    }


    // Phase 1.66: cancellation must unlink only the selected wait, while
    // sibling waits remain registered and are later completed by target exit.
    // The same production path also verifies deterministic virtual-time
    // timeout completion, scheduler wake admission and exact resource cleanup.
    {
        constexpr size_t kCycles = 48;
        constexpr uint64_t kThreadBase = 0x166000;
        constexpr uint64_t kTimeoutThreadBase = 0x167000;
        constexpr uint64_t kGuestDataBase = 0x8000;
        constexpr int64_t kTimeoutNs = 100;

        auto manager = std::make_shared<GuestProcessManager>();
        GuestProcessExecutor productionExecutor(manager);
        auto telemetry = std::make_shared<
            FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
        auto memory = std::make_unique<FaultInjectingExecutorAddressSpace>(
            telemetry, false, true);
        assert(initializeProductionExecutor(
            productionExecutor, std::move(memory)));

        using ProductionScheduler = GuestRoundRobinScheduler<GuestProcessExecutor>;
        using ProductionDisposition = ProductionScheduler::Disposition;
        ProductionScheduler scheduler(productionExecutor);

        // Cancel one of two waiters on the same target. The surviving waiter
        // must retain its single intrusive link and receive Success only when
        // the target exits through SVC #0x0A.
        for (size_t cycle = 0; cycle < kCycles; ++cycle) {
            const uint64_t targetId = kThreadBase + cycle * 8;
            const uint64_t waiter0Id = targetId + 1;
            const uint64_t waiter1Id = targetId + 2;
            const uint64_t cancellerId = targetId + 3;
            const uint64_t dataAddress = kGuestDataBase + cycle * 0x100;

            GuestProcessSyncRuntime::Handle targetHandle = 0;
            GuestProcessSyncRuntime::Handle waiter0Handle = 0;
            GuestProcessSyncRuntime::Handle waiter1Handle = 0;
            GuestProcessSyncRuntime::Handle cancellerHandle = 0;

            A64ThreadState targetContext{};
            targetContext.pc = 0x1000;
            targetContext.sp = 0xB000;
            assert(productionExecutor.addThread(targetId, targetContext));
            assert(productionExecutor.guestThreadHandle(targetId, targetHandle));
            assert(targetHandle != 0);

            const std::array<uint64_t, 2> waiterIds{{waiter0Id, waiter1Id}};
            std::array<GuestProcessSyncRuntime::Handle, 2> waiterHandles{{
                waiter0Handle, waiter1Handle}};
            for (size_t i = 0; i < waiterIds.size(); ++i) {
                A64ThreadState waiterContext{};
                waiterContext.pc = 0x1100;
                waiterContext.sp = 0xA000 - i * 0x100;
                waiterContext.x[0] = dataAddress + i * 0x10;
                waiterContext.x[1] = dataAddress + 0x40 + i * 0x10;
                waiterContext.x[2] = 1;
                waiterContext.x[3] = UINT64_MAX;
                assert(productionExecutor.addThread(waiterIds[i], waiterContext));
                assert(productionExecutor.guestThreadHandle(
                    waiterIds[i], waiterHandles[i]));
                assert(waiterHandles[i] != 0);

                const std::array<uint8_t, 4> handleBytes{{
                    static_cast<uint8_t>(targetHandle),
                    static_cast<uint8_t>(targetHandle >> 8u),
                    static_cast<uint8_t>(targetHandle >> 16u),
                    static_cast<uint8_t>(targetHandle >> 24u)}};
                const std::array<uint8_t, 4> sentinel{{0xFF, 0xFF, 0xFF, 0xFF}};
                bool written = false;
                assert(productionExecutor.withAddressSpace(
                    [&](GuestAddressSpace& guestMemory) {
                        written = guestMemory.write(
                            waiterContext.x[0], sentinel.data(), sentinel.size()) &&
                            guestMemory.write(
                            waiterContext.x[1], handleBytes.data(), handleBytes.size());
                    }));
                assert(written);
                assert(scheduler.enqueueReadyThread(waiterIds[i]));
            }

            A64ThreadState cancellerContext{};
            cancellerContext.pc = 0x1120;
            cancellerContext.sp = 0x9000;
            cancellerContext.x[0] = waiterHandles[0];
            assert(productionExecutor.addThread(cancellerId, cancellerContext));
            assert(productionExecutor.guestThreadHandle(
                cancellerId, cancellerHandle));
            assert(cancellerHandle != 0);
            // Queue the target behind the canceller before any SVC boundary:
            // the scheduler also admits ready threads discovered after dispatch.
            assert(scheduler.enqueueReadyThread(cancellerId));
            assert(scheduler.enqueueReadyThread(targetId));

            assert(scheduler.pendingCount() == 4);
            for (size_t i = 0; i < waiterIds.size(); ++i) {
                const auto step = scheduler.runNextSliceWithServices(1);
                assert(step.disposition == ProductionDisposition::ThreadBlocked);
                assert(step.threadId == waiterIds[i]);
                assert(step.serviceDisposition == GuestSvcDisposition::Blocked);
            }
            assert(scheduler.pendingCount() == 2);
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 2 &&
                           runtime.waiterLinkCountForTesting(targetHandle) == 2 &&
                           runtime.queuedCompletionCount() == 0;
                }));

            // The cancel request itself is a real guest SVC #0x19 carrying the
            // target waiter's thread handle in X0, as required by the SVC ABI.
            auto step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::ServiceHandled);
            assert(step.threadId == cancellerId);
            assert(step.serviceDisposition == GuestSvcDisposition::Handled);
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 1 &&
                           runtime.waiterLinkCountForTesting(targetHandle) == 1 &&
                           runtime.queuedCompletionCount() == 0;
                }));

            GuestProcessExecutor::ThreadRecord waiter0Record{};
            GuestProcessExecutor::ThreadRecord waiter1Record{};
            GuestProcessExecutor::ThreadRecord cancellerRecord{};
            assert(productionExecutor.thread(waiter0Id, waiter0Record));
            assert(waiter0Record.state == GuestProcessSession::ThreadState::Ready);
            assert(waiter0Record.context.x[0] ==
                static_cast<uint32_t>(GuestSyncSvcAbi::Result::Cancelled));
            assert(productionExecutor.thread(waiter1Id, waiter1Record));
            assert(waiter1Record.state == GuestProcessSession::ThreadState::Blocked);
            assert(productionExecutor.thread(cancellerId, cancellerRecord));
            assert(cancellerRecord.state == GuestProcessSession::ThreadState::Ready);
            assert(scheduler.queueInvariantReportForTesting().ok());

            // The target was already queued behind the canceller before either
            // waiter blocked. It exits next, waking only the still-registered
            // sibling; then both completed waiters consume their continuations.
            step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::ThreadExited);
            assert(step.threadId == targetId);
            assert(step.serviceDisposition == GuestSvcDisposition::ThreadExit);
            GuestProcessExecutor::ThreadRecord targetRecord{};
            assert(!productionExecutor.thread(targetId, targetRecord));
            assert(productionExecutor.thread(waiter1Id, waiter1Record));
            assert(waiter1Record.state == GuestProcessSession::ThreadState::Ready);
            assert(waiter1Record.context.x[0] ==
                static_cast<uint32_t>(GuestSyncSvcAbi::Result::Success));
            assert(productionExecutor.withSyncRuntime(
                [](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 0 &&
                           runtime.queuedCompletionCount() == 0;
                }));

            step = scheduler.runNextSliceWithServices(32);
            assert(step.disposition == ProductionDisposition::SliceBudgetYield);
            assert(step.threadId == waiter0Id);
            assert(step.requeued);
            assert(productionExecutor.thread(waiter0Id, waiter0Record));
            assert(waiter0Record.context.pc == 0x1104);
            assert(waiter0Record.context.x[0] ==
                static_cast<uint32_t>(GuestSyncSvcAbi::Result::Cancelled));

            step = scheduler.runNextSliceWithServices(32);
            assert(step.disposition == ProductionDisposition::SliceBudgetYield);
            assert(step.threadId == cancellerId);
            assert(step.requeued);
            assert(productionExecutor.thread(cancellerId, cancellerRecord));
            assert(cancellerRecord.context.pc == 0x1124);

            step = scheduler.runNextSliceWithServices(32);
            assert(step.disposition == ProductionDisposition::SliceBudgetYield);
            assert(step.threadId == waiter1Id);
            assert(step.requeued);
            assert(productionExecutor.thread(waiter1Id, waiter1Record));
            assert(waiter1Record.context.pc == 0x1104);
            assert(waiter1Record.context.x[0] ==
                static_cast<uint32_t>(GuestSyncSvcAbi::Result::Success));

            assert(productionExecutor.withAddressSpace(
                [&](GuestAddressSpace& guestMemory) {
                    assert(readU32(guestMemory, dataAddress) == UINT32_MAX);
                    assert(readU32(guestMemory, dataAddress + 0x10) == 0);
                }));

            for (uint64_t id : {waiter0Id, waiter1Id, cancellerId}) {
                scheduler.eraseReadyThread(id);
                assert(productionExecutor.terminateThread(id));
                assert(productionExecutor.reapExitedThread(id));
            }
            assert(closeProductionHandle(productionExecutor, targetHandle));
            assert(closeProductionHandle(productionExecutor, waiterHandles[0]));
            assert(closeProductionHandle(productionExecutor, waiterHandles[1]));
            assert(closeProductionHandle(productionExecutor, cancellerHandle));
            assert(scheduler.pendingCount() == 0);
            assert(scheduler.queueInvariantReportForTesting().ok());
            step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::Idle);
            assert(scheduler.readyQueueEntryCountForTesting() == 0);
            assert(scheduler.pendingSyncWakeCount() == 0);
            assert(productionExecutor.threadCount() == 0);
            assert(productionExecutor.liveThreadCount() == 0);
            assert(productionExecutor.activeAdapterCount() == 0);
            assert(productionExecutor.activeProcessorSlotCount() == 0);
            assert(productionExecutor.threadLocalRegionCount() == 0);
            assert(productionHandleCount(productionExecutor) == 0);
        }

        // Timeout completion is driven solely by the runtime's virtual clock;
        // advancing to one nanosecond before the deadline must not wake the
        // guest, while the final nanosecond must produce one TimedOut result.
        for (size_t cycle = 0; cycle < kCycles; ++cycle) {
            const uint64_t targetId = kTimeoutThreadBase + cycle * 4;
            const uint64_t waiterId = targetId + 1;
            const uint64_t dataAddress = kGuestDataBase + 0x5000 + cycle * 0x80;
            GuestProcessSyncRuntime::Handle targetHandle = 0;
            GuestProcessSyncRuntime::Handle waiterHandle = 0;

            A64ThreadState targetContext{};
            targetContext.pc = 0x1000;
            targetContext.sp = 0xB000;
            assert(productionExecutor.addThread(targetId, targetContext));
            assert(productionExecutor.guestThreadHandle(targetId, targetHandle));
            assert(targetHandle != 0);

            A64ThreadState waiterContext{};
            waiterContext.pc = 0x1100;
            waiterContext.sp = 0xA000;
            waiterContext.x[0] = dataAddress;
            waiterContext.x[1] = dataAddress + 0x40;
            waiterContext.x[2] = 1;
            waiterContext.x[3] = static_cast<uint64_t>(kTimeoutNs);
            assert(productionExecutor.addThread(waiterId, waiterContext));
            assert(productionExecutor.guestThreadHandle(waiterId, waiterHandle));
            assert(waiterHandle != 0);

            const std::array<uint8_t, 4> handleBytes{{
                static_cast<uint8_t>(targetHandle),
                static_cast<uint8_t>(targetHandle >> 8u),
                static_cast<uint8_t>(targetHandle >> 16u),
                static_cast<uint8_t>(targetHandle >> 24u)}};
            const std::array<uint8_t, 4> sentinel{{0xFF, 0xFF, 0xFF, 0xFF}};
            bool written = false;
            assert(productionExecutor.withAddressSpace(
                [&](GuestAddressSpace& guestMemory) {
                    written = guestMemory.write(
                        dataAddress, sentinel.data(), sentinel.size()) &&
                        guestMemory.write(
                        dataAddress + 0x40, handleBytes.data(), handleBytes.size());
                }));
            assert(written);
            assert(scheduler.enqueueReadyThread(waiterId));

            auto step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::ThreadBlocked);
            assert(step.threadId == waiterId);
            // A ready target is auto-admitted at the blocking SVC boundary.
            // Remove its queue entry so the timeout path alone resumes the waiter.
            assert(scheduler.contains(targetId));
            scheduler.eraseReadyThread(targetId);
            assert(!scheduler.contains(targetId));
            assert(productionExecutor.withSyncRuntime(
                [](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 1 &&
                           runtime.queuedCompletionCount() == 0;
                }));

            assert(productionExecutor.withSyncRuntime(
                [](GuestProcessSyncRuntime& runtime) {
                    runtime.advanceTime(static_cast<uint64_t>(kTimeoutNs - 1));
                    return runtime.pendingWaitCount() == 1 &&
                           runtime.queuedCompletionCount() == 0 &&
                           runtime.virtualTimeNs() % static_cast<uint64_t>(kTimeoutNs) ==
                               static_cast<uint64_t>(kTimeoutNs - 1);
                }));
            assert(productionExecutor.withSyncRuntime(
                [](GuestProcessSyncRuntime& runtime) {
                    runtime.advanceTime(1);
                    return runtime.pendingWaitCount() == 0 &&
                           runtime.queuedCompletionCount() == 1 &&
                           runtime.virtualTimeNs() % static_cast<uint64_t>(kTimeoutNs) == 0;
                }));

            step = scheduler.runNextSliceWithServices(32);
            assert(step.disposition == ProductionDisposition::SliceBudgetYield);
            assert(step.threadId == waiterId);
            assert(step.requeued);
            GuestProcessExecutor::ThreadRecord waiterRecord{};
            assert(productionExecutor.thread(waiterId, waiterRecord));
            assert(waiterRecord.state == GuestProcessSession::ThreadState::Ready);
            assert(waiterRecord.context.pc == 0x1104);
            assert(waiterRecord.context.x[0] ==
                static_cast<uint32_t>(GuestSyncSvcAbi::Result::TimedOut));
            assert(productionExecutor.withAddressSpace(
                [&](GuestAddressSpace& guestMemory) {
                    assert(readU32(guestMemory, dataAddress) == UINT32_MAX);
                }));
            assert(productionExecutor.withSyncRuntime(
                [](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 0 &&
                           runtime.queuedCompletionCount() == 0;
                }));

            scheduler.eraseReadyThread(waiterId);
            assert(productionExecutor.terminateThread(waiterId));
            assert(productionExecutor.reapExitedThread(waiterId));
            assert(productionExecutor.terminateThread(targetId));
            assert(productionExecutor.reapExitedThread(targetId));
            assert(closeProductionHandle(productionExecutor, targetHandle));
            assert(closeProductionHandle(productionExecutor, waiterHandle));
            assert(scheduler.pendingCount() == 0);
            assert(scheduler.queueInvariantReportForTesting().ok());
            step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::Idle);
            assert(scheduler.readyQueueEntryCountForTesting() == 0);
            assert(scheduler.pendingSyncWakeCount() == 0);
            assert(productionExecutor.threadCount() == 0);
            assert(productionExecutor.liveThreadCount() == 0);
            assert(productionExecutor.activeAdapterCount() == 0);
            assert(productionExecutor.activeProcessorSlotCount() == 0);
            assert(productionExecutor.threadLocalRegionCount() == 0);
            assert(productionHandleCount(productionExecutor) == 0);
        }

        assert(manager->processCount() == 1);
        productionExecutor.reset();
        assert(productionExecutor.state() == GuestProcessSession::State::Empty);
        assert(!productionExecutor.hasAddressSpace());
        assert(!productionExecutor.hasExclusiveMonitor());
        assert(manager->processCount() == 0);
    }


    // Phase 1.67: exercise the production guest WaitSynchronization SVC with
    // two independent event objects. Signaling the second object must complete
    // the wait with caller index 1, unlink the waiter's first-object backlink,
    // and make a later signal on that first object unable to queue a duplicate.
    {
        constexpr size_t kCycles = 64;
        constexpr uint64_t kThreadBase = 0x167000;
        constexpr uint64_t kGuestDataBase = 0x3000;

        auto manager = std::make_shared<GuestProcessManager>();
        GuestProcessExecutor productionExecutor(manager);
        auto telemetry = std::make_shared<
            FaultInjectingExecutorAddressSpace::ReleaseTelemetry>();
        auto memory = std::make_unique<FaultInjectingExecutorAddressSpace>(
            telemetry, false, true);
        assert(initializeProductionExecutor(
            productionExecutor, std::move(memory)));

        using ProductionScheduler = GuestRoundRobinScheduler<GuestProcessExecutor>;
        using ProductionDisposition = ProductionScheduler::Disposition;
        ProductionScheduler scheduler(productionExecutor);

        for (size_t cycle = 0; cycle < kCycles; ++cycle) {
            const uint64_t waiterId = kThreadBase + cycle;
            const uint64_t dataAddress = kGuestDataBase + cycle * 0x80;
            const uint64_t handlesAddress = dataAddress + 8;

            GuestProcessSyncRuntime::Handle writeA = 0;
            GuestProcessSyncRuntime::Handle readA = 0;
            GuestProcessSyncRuntime::Handle writeB = 0;
            GuestProcessSyncRuntime::Handle readB = 0;
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    const auto first = runtime.createEventPair(writeA, readA);
                    const auto second = runtime.createEventPair(writeB, readB);
                    return first == GuestProcessHandleTable::Result::Success &&
                           second == GuestProcessHandleTable::Result::Success &&
                           writeA != 0 && readA != 0 && writeB != 0 && readB != 0;
                }));

            A64ThreadState waiterContext{};
            waiterContext.pc = 0x1100;
            waiterContext.sp = 0xA000;
            waiterContext.x[0] = dataAddress;
            waiterContext.x[1] = handlesAddress;
            waiterContext.x[2] = 2;
            waiterContext.x[3] = UINT64_MAX; // Infinite wait over both events.

            GuestProcessSyncRuntime::Handle waiterHandle = 0;
            assert(productionExecutor.addThread(waiterId, waiterContext));
            assert(productionExecutor.guestThreadHandle(waiterId, waiterHandle));
            assert(waiterHandle != 0);

            const std::array<uint8_t, 8> handleBytes{{
                static_cast<uint8_t>(readA),
                static_cast<uint8_t>(readA >> 8),
                static_cast<uint8_t>(readA >> 16),
                static_cast<uint8_t>(readA >> 24),
                static_cast<uint8_t>(readB),
                static_cast<uint8_t>(readB >> 8),
                static_cast<uint8_t>(readB >> 16),
                static_cast<uint8_t>(readB >> 24),
            }};
            const std::array<uint8_t, 4> sentinel{{0xFF, 0xFF, 0xFF, 0xFF}};
            bool dataWritten = false;
            assert(productionExecutor.withAddressSpace(
                [&](GuestAddressSpace& guestMemory) {
                    dataWritten = guestMemory.write(
                        dataAddress, sentinel.data(), sentinel.size()) &&
                        guestMemory.write(
                        handlesAddress, handleBytes.data(), handleBytes.size());
                }));
            assert(dataWritten);

            assert(scheduler.enqueueReadyThread(waiterId));
            auto step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::ThreadBlocked);
            assert(step.threadId == waiterId);
            assert(step.serviceDisposition == GuestSvcDisposition::Blocked);

            GuestProcessExecutor::ThreadRecord waiterRecord{};
            assert(productionExecutor.thread(waiterId, waiterRecord));
            assert(waiterRecord.state == GuestProcessSession::ThreadState::Blocked);
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 1 &&
                           runtime.queuedCompletionCount() == 0 &&
                           runtime.waiterLinkCountForTesting(readA) == 1 &&
                           runtime.waiterLinkCountForTesting(readB) == 1;
                }));

            // B is the first signaled object, so the SVC result must report its
            // original caller-array index (1), not an internal queue position.
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    return runtime.signalEvent(writeB) ==
                           GuestSyncSvcAbi::Result::Success;
                }));
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 0 &&
                           runtime.queuedCompletionCount() == 1 &&
                           runtime.waiterLinkCountForTesting(readA) == 0 &&
                           runtime.waiterLinkCountForTesting(readB) == 0;
                }));

            // A later signal on A must not replace B's result or enqueue a
            // second completion after the wait has already been detached.
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    return runtime.signalEvent(writeA) ==
                           GuestSyncSvcAbi::Result::Success;
                }));
            assert(productionExecutor.withSyncRuntime(
                [&](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 0 &&
                           runtime.queuedCompletionCount() == 1 &&
                           runtime.waiterLinkCountForTesting(readA) == 0 &&
                           runtime.waiterLinkCountForTesting(readB) == 0;
                }));

            step = scheduler.runNextSliceWithServices(32);
            assert(step.disposition == ProductionDisposition::SliceBudgetYield);
            assert(step.threadId == waiterId);
            assert(step.requeued);
            assert(productionExecutor.thread(waiterId, waiterRecord));
            assert(waiterRecord.state == GuestProcessSession::ThreadState::Ready);
            assert(waiterRecord.context.pc == 0x1104);
            assert(waiterRecord.context.x[0] ==
                static_cast<uint32_t>(GuestSyncSvcAbi::Result::Success));
            assert(productionExecutor.withAddressSpace(
                [&](GuestAddressSpace& guestMemory) {
                    assert(readU32(guestMemory, dataAddress) == 1);
                }));
            assert(productionExecutor.withSyncRuntime(
                [](GuestProcessSyncRuntime& runtime) {
                    return runtime.pendingWaitCount() == 0 &&
                           runtime.queuedCompletionCount() == 0;
                }));
            assert(scheduler.queueInvariantReportForTesting().ok());

            scheduler.eraseReadyThread(waiterId);
            assert(productionExecutor.terminateThread(waiterId));
            assert(productionExecutor.reapExitedThread(waiterId));
            for (const auto handle : {waiterHandle, writeA, readA, writeB, readB})
                assert(closeProductionHandle(productionExecutor, handle));

            assert(scheduler.pendingCount() == 0);
            // Drain the lazy FIFO tombstone created by O(1) ready-ticket
            // invalidation before checking the physical queue size.
            step = scheduler.runNextSliceWithServices(1);
            assert(step.disposition == ProductionDisposition::Idle);
            assert(scheduler.readyQueueEntryCountForTesting() == 0);
            assert(scheduler.pendingSyncWakeCount() == 0);
            assert(productionExecutor.threadCount() == 0);
            assert(productionExecutor.liveThreadCount() == 0);
            assert(productionExecutor.activeAdapterCount() == 0);
            assert(productionExecutor.activeProcessorSlotCount() == 0);
            assert(productionExecutor.threadLocalRegionCount() == 0);
            assert(productionHandleCount(productionExecutor) == 0);
        }

        assert(manager->processCount() == 1);
        productionExecutor.reset();
        assert(productionExecutor.state() == GuestProcessSession::State::Empty);
        assert(!productionExecutor.hasAddressSpace());
        assert(!productionExecutor.hasExclusiveMonitor());
        assert(manager->processCount() == 0);
    }

    return 0;
}
