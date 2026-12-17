#include "guest_process_scheduler.h"
#include "cooperative_sync_domain.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <deque>
#include <memory>
#include <unordered_map>
#include <vector>

class TestAddressSpace final : public peanuts::cpu::GuestAddressSpace {
public:
    bool read(uint64_t, uint8_t*, size_t) override { return false; }
    bool write(uint64_t, const uint8_t*, size_t) override { return false; }
    peanuts::cpu::GuestCompareWriteResult compareWrite(
        uint64_t, const uint8_t*, const uint8_t*, size_t) override {
        return peanuts::cpu::GuestCompareWriteResult::InvalidRange;
    }
    bool fetchCode(uint64_t, uint32_t&) override { return false; }
};

class FakeExecutor {
public:
    using Session = peanuts::runtime::GuestProcessSession;
    using ThreadRecord = Session::ThreadRecord;

    bool initialize() {
        return session_.create(std::make_unique<TestAddressSpace>()) &&
               session_.beginLoading() && session_.finishLoading();
    }

    bool addThread(uint64_t id) {
        peanuts::cpu::A64ThreadState context{};
        context.pc = 0x1000 + (id * 0x100);
        context.sp = 0x8000 + (id * 0x100);
        return session_.addThread(id, context);
    }

    void plan(uint64_t id, peanuts::cpu::ExitKind kind, uint32_t svc = 0) {
        peanuts::cpu::ExitRecord exit{};
        exit.kind = kind;
        exit.svcNumber = svc;
        plans_[id].push_back(exit);
    }

    Session::State state() const { return session_.state(); }
    uint64_t lifecycleGeneration() const { return session_.lifecycleGeneration(); }

    bool thread(uint64_t id, ThreadRecord& out) const {
        return session_.thread(id, out);
    }

    peanuts::cpu::GuestSvcResult dispatchSvc(
        uint64_t id, const peanuts::cpu::ExitRecord& exit) {
        using namespace peanuts::cpu;
        if (exit.kind != ExitKind::SupervisorCall)
            return {GuestSvcDisposition::Invalid, exit.svcNumber};

        ThreadRecord record{};
        if (session_.state() != Session::State::Ready ||
            !session_.thread(id, record) ||
            record.state != Session::ThreadState::Ready ||
            record.lastExit.kind != ExitKind::SupervisorCall ||
            record.lastExit.svcNumber != exit.svcNumber ||
            record.lastExit.guestPc != exit.guestPc) {
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        }

        if (exit.svcNumber == 0x13) {
            ++record.context.x[0];
            if (!session_.updateReadyThreadContext(id, record.context))
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            return {GuestSvcDisposition::Handled, exit.svcNumber};
        }
        if (exit.svcNumber == 0x14) {
            record.context.x[0] = 0xBEEF;
            if (!session_.blockReadyThread(id, record.context, exit))
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            return {GuestSvcDisposition::Blocked, exit.svcNumber};
        }
        if (exit.svcNumber == 0x0A) {
            if (!session_.terminateThread(id))
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            return {GuestSvcDisposition::ThreadExit, exit.svcNumber};
        }
        if (exit.svcNumber == 0x07) {
            if (!session_.requestStop())
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            return {GuestSvcDisposition::ProcessExit, exit.svcNumber};
        }
        if (exit.svcNumber == 0x66)
            return {GuestSvcDisposition::Invalid, exit.svcNumber};

        ExitRecord unsupported = exit;
        unsupported.kind = ExitKind::UnsupportedSupervisorCall;
        if (!session_.failReadyThread(id, record.context, unsupported))
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        return {GuestSvcDisposition::Unsupported, exit.svcNumber};
    }

    peanuts::cpu::ExitRecord runSlice(uint64_t id, uint64_t budget) {
        peanuts::cpu::ExitRecord rejected{};
        rejected.kind = peanuts::cpu::ExitKind::InvalidRequest;
        if (budget == 0 || !session_.startThread(id)) return rejected;

        ThreadRecord record{};
        if (!session_.thread(id, record)) return rejected;
        auto exit = peanuts::cpu::ExitRecord{};
        auto plan = plans_.find(id);
        if (plan != plans_.end() && !plan->second.empty()) {
            exit = plan->second.front();
            plan->second.pop_front();
        } else {
            exit.kind = peanuts::cpu::ExitKind::SliceBudgetExhausted;
        }

        record.context.pc += 4;
        exit.guestPc = record.context.pc;
        if (!session_.saveThreadExit(id, record.context, exit)) {
            exit.kind = peanuts::cpu::ExitKind::UnexpectedHalt;
            session_.saveThreadExit(id, record.context, exit);
        }
        executionOrder_.push_back(id);
        return exit;
    }

    const std::vector<uint64_t>& executionOrder() const { return executionOrder_; }
    Session& session() { return session_; }
    bool resumeThread(uint64_t id) {
        if (resumeFailuresRemaining_ != 0) {
            --resumeFailuresRemaining_;
            return false;
        }
        return session_.resumeThread(id);
    }
    void rejectNextResumeForTest() { rejectNextResumeAttemptsForTest(1); }
    void rejectNextResumeAttemptsForTest(size_t count) {
        resumeFailuresRemaining_ = count;
    }
    bool terminateThread(uint64_t id) { return session_.terminateThread(id); }

private:
    Session session_;
    std::unordered_map<uint64_t, std::deque<peanuts::cpu::ExitRecord>> plans_;
    std::vector<uint64_t> executionOrder_;
    size_t resumeFailuresRemaining_ = 0;

};

// Executor variant that exposes the scheduler's optional reap hook and can
// inject transient failures without changing the base scheduler test fixture.
class RetryableReapExecutor final : public FakeExecutor {
public:
    void failNextReapAttemptsForTest(size_t count) {
        reapFailuresRemaining_ = count;
    }

    bool reapExitedThread(uint64_t id) {
        reapAttemptOrder_.push_back(id);
        ThreadRecord record{};
        if (!thread(id, record) ||
            record.state != Session::ThreadState::Exited)
            return false;
        if (reapFailuresRemaining_ != 0) {
            --reapFailuresRemaining_;
            return false;
        }
        return session().removeExitedThread(id);
    }

    const std::vector<uint64_t>& reapAttemptOrderForTesting() const {
        return reapAttemptOrder_;
    }

private:
    size_t reapFailuresRemaining_ = 0;
    std::vector<uint64_t> reapAttemptOrder_;
};

int main() {
    using Scheduler = peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
    using Disposition = Scheduler::Disposition;
    using ExitKind = peanuts::cpu::ExitKind;
    using SvcDisposition = peanuts::cpu::GuestSvcDisposition;

    // Exiting an owner with several held mutexes must report every direct
    // FIFO handoff so the scheduler can admit all newly runnable waiters.
    {
        using SyncDomain = peanuts::runtime::CooperativeSyncDomain;
        SyncDomain sync;
        constexpr uint64_t owner = 0xA100;
        constexpr uint64_t firstMutex = 0xA001;
        constexpr uint64_t secondMutex = 0xA002;
        constexpr uint64_t thirdMutex = 0xA003;
        constexpr uint64_t firstWaiter = 0xA101;
        constexpr uint64_t firstMutexFollower = 0xA105;
        constexpr uint64_t secondWaiter = 0xA102;
        constexpr uint64_t thirdWaiter = 0xA103;

        assert(sync.lockMutex(firstMutex, owner) == SyncDomain::LockResult::Acquired);
        assert(sync.lockMutex(firstMutex, firstWaiter) == SyncDomain::LockResult::Blocked);
        assert(sync.lockMutex(firstMutex, firstMutexFollower) ==
               SyncDomain::LockResult::Blocked);
        assert(sync.lockMutex(secondMutex, owner) == SyncDomain::LockResult::Acquired);
        assert(sync.lockMutex(secondMutex, secondWaiter) ==
               SyncDomain::LockResult::Blocked);
        assert(sync.lockMutex(thirdMutex, owner) == SyncDomain::LockResult::Acquired);
        assert(sync.lockMutex(thirdMutex, thirdWaiter) ==
               SyncDomain::LockResult::Blocked);

        SyncDomain::CancellationResult cancelled{};
        assert(sync.prepareThreadTermination(owner, cancelled));
        // Preflight is allocation-only: ownership and waiter registration must
        // remain intact until the scheduler has successfully terminated owner.
        assert(sync.mutexOwner(firstMutex) == owner);
        assert(sync.mutexOwner(secondMutex) == owner);
        assert(sync.mutexOwner(thirdMutex) == owner);
        assert(sync.isBlocked(firstWaiter) && sync.isBlocked(secondWaiter) &&
               sync.isBlocked(thirdWaiter));
        assert(sync.terminateThread(owner, cancelled));
        assert(cancelled.ok);
        assert((cancelled.awakenedThreads ==
                std::vector<uint64_t>{firstWaiter, secondWaiter, thirdWaiter}));
        assert(sync.mutexOwner(firstMutex) == firstWaiter);
        assert(sync.mutexOwner(secondMutex) == secondWaiter);
        assert(sync.mutexOwner(thirdMutex) == thirdWaiter);
        assert(sync.mutexWaiterCount(firstMutex) == 1);
        assert(sync.isBlocked(firstMutexFollower));
        assert(!sync.isBlocked(firstWaiter) && !sync.isBlocked(secondWaiter) &&
               !sync.isBlocked(thirdWaiter));

        const auto followerWake = sync.unlockMutex(firstMutex, firstWaiter);
        assert(followerWake.ok && followerWake.threadId == firstMutexFollower);
        assert(sync.mutexOwner(firstMutex) == firstMutexFollower);
        assert(!sync.isBlocked(firstMutexFollower));
    }

    // Indexed queue membership keeps duplicate checks off the scheduler hot path.
    {
        FakeExecutor indexedExecutor;
        assert(indexedExecutor.initialize());
        constexpr size_t indexedCount = 96;
        constexpr uint64_t indexedBase = 0xE000;
        for (size_t i = 0; i < indexedCount; ++i)
            assert(indexedExecutor.addThread(indexedBase + i));
        Scheduler indexedScheduler(indexedExecutor);
        for (size_t i = 0; i < indexedCount; ++i)
            assert(indexedScheduler.enqueueReadyThread(indexedBase + i));
        assert(indexedScheduler.pendingCount() == indexedCount);
        for (size_t i = 0; i < indexedCount; ++i)
            assert(!indexedScheduler.enqueueReadyThread(indexedBase + i));
        for (size_t i = 0; i < indexedCount; ++i) {
            const auto indexedStep = indexedScheduler.runNextSlice(50);
            assert(indexedStep.disposition == Disposition::SliceBudgetYield);
            assert(indexedStep.threadId == indexedBase + i && indexedStep.requeued);
            assert(indexedScheduler.contains(indexedBase + i));
        }
        assert(indexedScheduler.pendingCount() == indexedCount);
        indexedScheduler.eraseReadyThread(indexedBase + indexedCount / 2);
        assert(!indexedScheduler.contains(indexedBase + indexedCount / 2));
        assert(indexedScheduler.pendingCount() == indexedCount - 1);
        assert(indexedScheduler.enqueueReadyThread(indexedBase + indexedCount / 2));
        assert(indexedScheduler.pendingCount() == indexedCount);
        indexedScheduler.clear();
        assert(indexedScheduler.pendingCount() == 0);
        for (size_t i = 0; i < indexedCount; ++i)
            assert(!indexedScheduler.contains(indexedBase + i));
    }

    // Ticketed cancellation invalidates old FIFO entries without shifting the queue.
    {
        FakeExecutor ticketExecutor;
        assert(ticketExecutor.initialize());
        constexpr size_t ticketCount = 12;
        constexpr uint64_t ticketBase = 0xE100;
        for (size_t i = 0; i < ticketCount; ++i)
            assert(ticketExecutor.addThread(ticketBase + i));
        Scheduler ticketScheduler(ticketExecutor);
        for (size_t i = 0; i < ticketCount; ++i)
            assert(ticketScheduler.enqueueReadyThread(ticketBase + i));

        for (const size_t index : {size_t{2}, size_t{5}, size_t{7}})
            ticketScheduler.eraseReadyThread(ticketBase + index);
        assert(ticketScheduler.pendingCount() == ticketCount - 3);
        assert(ticketScheduler.readyQueueEntryCountForTesting() == ticketCount);

        for (const size_t index : {size_t{2}, size_t{5}, size_t{7}})
            assert(ticketScheduler.enqueueReadyThread(ticketBase + index));
        assert(ticketScheduler.pendingCount() == ticketCount);

        const std::array<size_t, ticketCount> expectedOrder{{
            0, 1, 3, 4, 6, 8, 9, 10, 11, 2, 5, 7
        }};
        for (const size_t index : expectedOrder) {
            const auto ticketStep = ticketScheduler.runNextSlice(50);
            assert(ticketStep.disposition == Disposition::SliceBudgetYield);
            assert(ticketStep.threadId == ticketBase + index);
        }
        assert(ticketScheduler.pendingCount() == ticketCount);
        ticketScheduler.clear();
        assert(ticketScheduler.pendingCount() == 0);
        assert(ticketScheduler.readyQueueEntryCountForTesting() == 0);
    }

    // Stale ready tickets are retired incrementally rather than by a
    // full-deque compaction inside enqueue or a scheduler hot-path call.
    {
        FakeExecutor compactExecutor;
        assert(compactExecutor.initialize());
        constexpr size_t compactCount = 96;
        constexpr uint64_t compactBase = 0xE200;
        for (size_t i = 0; i < compactCount; ++i)
            assert(compactExecutor.addThread(compactBase + i));
        Scheduler compactScheduler(compactExecutor);
        for (size_t i = 0; i < compactCount; ++i)
            assert(compactScheduler.enqueueReadyThread(compactBase + i));
        for (size_t i = 0; i < 70; ++i)
            compactScheduler.eraseReadyThread(compactBase + i);
        assert(compactScheduler.pendingCount() == compactCount - 70);
        assert(compactScheduler.readyQueueEntryCountForTesting() == compactCount);
        assert(compactScheduler.enqueueReadyThread(compactBase));
        assert(compactScheduler.readyQueueEntryCountForTesting() == compactCount + 1);
        assert(compactScheduler.pendingCount() == compactCount - 70 + 1);

        for (size_t turn = 0; turn < 4; ++turn) {
            const auto maintenanceStep = compactScheduler.runNextSlice(50);
            assert(maintenanceStep.disposition ==
                   Disposition::QueueMaintenancePending);
            assert(compactScheduler.readyQueueEntryCountForTesting() ==
                   compactCount + 1 -
                       ((turn + 1) * Scheduler::kMaxReadyQueueEntriesVisitedPerTurn));
        }
        const auto firstRunnable = compactScheduler.runNextSlice(50);
        assert(firstRunnable.disposition == Disposition::SliceBudgetYield);
        assert(firstRunnable.threadId == compactBase + 70);
        assert(compactScheduler.readyQueueEntryCountForTesting() ==
               compactCount - 70 + 1);
        assert(compactScheduler.pendingCount() == compactCount - 70 + 1);
        compactScheduler.clear();
    }

    FakeExecutor executor;
    assert(executor.initialize());
    assert(executor.addThread(1));
    assert(executor.addThread(2));
    assert(executor.addThread(3));
    executor.plan(1, ExitKind::SliceBudgetExhausted);  // first turn rotates to tail
    executor.plan(2, ExitKind::SupervisorCall, 0);      // controlled yield
    executor.plan(1, ExitKind::SupervisorCall, 0x0A);   // kernel/service boundary

    Scheduler scheduler(executor);
    assert(!scheduler.enqueueReadyThread(99));
    assert(scheduler.enqueueReadyThread(1));
    assert(scheduler.enqueueReadyThread(2));
    assert(scheduler.enqueueReadyThread(3));
    assert(!scheduler.enqueueReadyThread(2));
    assert(scheduler.pendingCount() == 3);

    const auto invalid = scheduler.runNextSlice(0);
    assert(invalid.disposition == Disposition::InvalidBudget);
    assert(scheduler.pendingCount() == 3);
    assert(executor.executionOrder().empty());

    // FIFO order is retained while budget exhaustion and SVC #0 rotate to tail.
    auto step = scheduler.runNextSlice(50);
    assert(step.disposition == Disposition::SliceBudgetYield);
    assert(step.threadId == 1 && step.requeued);
    step = scheduler.runNextSlice(50);
    assert(step.disposition == Disposition::CooperativeYield);
    assert(step.threadId == 2 && step.requeued);
    step = scheduler.runNextSlice(50);
    assert(step.disposition == Disposition::SliceBudgetYield);
    assert(step.threadId == 3 && step.requeued);
    assert((executor.executionOrder() == std::vector<uint64_t>{1, 2, 3}));

    // The low-level API still exposes a nonzero SVC to an explicit service owner.
    step = scheduler.runNextSlice(50);
    assert(step.disposition == Disposition::KernelServiceBoundary);
    assert(step.threadId == 1 && !step.requeued);
    assert(step.exit.kind == ExitKind::SupervisorCall && step.exit.svcNumber == 0x0A);
    assert(!scheduler.contains(1));
    assert(scheduler.pendingCount() == 2);
    assert(scheduler.enqueueReadyThread(1));
    assert(scheduler.pendingCount() == 3);

    // A stale queued thread is skipped while later runnable work still advances.
    scheduler.clear();
    assert(executor.session().terminateThread(3));
    assert(scheduler.enqueueReadyThread(1));
    assert(scheduler.enqueueReadyThread(2));
    assert(executor.session().terminateThread(2));
    step = scheduler.runNextSlice(50);
    assert(step.disposition == Disposition::SliceBudgetYield && step.threadId == 1);
    assert(scheduler.contains(2));
    step = scheduler.runNextSlice(50);
    assert(step.disposition == Disposition::SliceBudgetYield && step.threadId == 1);
    assert(!scheduler.contains(2) && scheduler.pendingCount() == 1);

    // The service-aware path resumes only synchronous handled SVCs whose thread
    // remains Ready. It then completes a separate ExitThread boundary.
    FakeExecutor handledExecutor;
    assert(handledExecutor.initialize() && handledExecutor.addThread(10));
    handledExecutor.plan(10, ExitKind::SupervisorCall, 0x13);
    handledExecutor.plan(10, ExitKind::SliceBudgetExhausted);
    handledExecutor.plan(10, ExitKind::SupervisorCall, 0x0A);
    Scheduler handledScheduler(handledExecutor);
    assert(handledScheduler.enqueueReadyThread(10));
    step = handledScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::ServiceHandled);
    assert(step.serviceDisposition == SvcDisposition::Handled);
    assert(step.threadId == 10 && step.requeued);
    assert(handledScheduler.pendingCount() == 1);
    FakeExecutor::ThreadRecord handledRecord{};
    assert(handledExecutor.thread(10, handledRecord));
    assert(handledRecord.state == FakeExecutor::Session::ThreadState::Ready);
    assert(handledRecord.context.x[0] == 1);

    step = handledScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::SliceBudgetYield && step.requeued);
    step = handledScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::ThreadExited);
    assert(step.serviceDisposition == SvcDisposition::ThreadExit);
    assert(step.threadId == 10 && !step.requeued);
    assert(handledScheduler.pendingCount() == 0);
    assert(handledExecutor.dispatchSvc(10, step.exit).disposition ==
           SvcDisposition::Invalid);

    // ExitProcess is terminal: all thread records are retired and the remaining
    // ready queue is cleared rather than trying to execute a sibling.
    FakeExecutor processExitExecutor;
    assert(processExitExecutor.initialize());
    assert(processExitExecutor.addThread(41));
    assert(processExitExecutor.addThread(42));
    processExitExecutor.plan(41, ExitKind::SupervisorCall, 0x07);
    Scheduler processExitScheduler(processExitExecutor);
    assert(processExitScheduler.enqueueReadyThread(41));
    assert(processExitScheduler.enqueueReadyThread(42));
    step = processExitScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::ProcessStopped);
    assert(step.serviceDisposition == SvcDisposition::ProcessExit);
    assert(processExitScheduler.pendingCount() == 0);
    FakeExecutor::ThreadRecord exitedCurrent{}, exitedSibling{};
    assert(processExitExecutor.thread(41, exitedCurrent));
    assert(processExitExecutor.thread(42, exitedSibling));
    assert(exitedCurrent.state == FakeExecutor::Session::ThreadState::Exited);
    assert(exitedSibling.state == FakeExecutor::Session::ThreadState::Exited);
    assert(!processExitScheduler.enqueueReadyThread(42));
    assert(processExitScheduler.runNextSliceWithServices(50).disposition ==
           Disposition::ProcessStopped);

    // Unsupported SVCs fault the process and cancel all further scheduling.
    FakeExecutor faultExecutor;
    assert(faultExecutor.initialize());
    assert(faultExecutor.addThread(9));
    assert(faultExecutor.addThread(90));
    faultExecutor.plan(9, ExitKind::SupervisorCall, 0x1234);
    Scheduler faultScheduler(faultExecutor);
    assert(faultScheduler.enqueueReadyThread(9));
    assert(faultScheduler.enqueueReadyThread(90));
    step = faultScheduler.runNextSliceWithServices(10);
    assert(step.disposition == Disposition::ProcessFaulted);
    assert(step.serviceDisposition == SvcDisposition::Unsupported);
    assert(step.threadId == 9 && !step.requeued);
    assert(faultScheduler.pendingCount() == 0);
    FakeExecutor::ThreadRecord faulted{}, untouched{};
    assert(faultExecutor.thread(9, faulted));
    assert(faulted.state == FakeExecutor::Session::ThreadState::Faulted);
    assert(faulted.lastExit.kind == ExitKind::UnsupportedSupervisorCall);
    assert(faultExecutor.thread(90, untouched));
    assert(untouched.state == FakeExecutor::Session::ThreadState::Ready);
    assert(!faultScheduler.enqueueReadyThread(90));

    // An Invalid service result is fail-closed: the still-Ready thread is not
    // silently resumed and cannot be selected repeatedly at the same SVC.
    FakeExecutor rejectedServiceExecutor;
    assert(rejectedServiceExecutor.initialize() && rejectedServiceExecutor.addThread(66));
    rejectedServiceExecutor.plan(66, ExitKind::SupervisorCall, 0x66);
    Scheduler rejectedServiceScheduler(rejectedServiceExecutor);
    assert(rejectedServiceScheduler.enqueueReadyThread(66));
    step = rejectedServiceScheduler.runNextSliceWithServices(10);
    assert(step.disposition == Disposition::ServiceRejected);
    assert(step.serviceDisposition == SvcDisposition::Invalid);
    assert(!step.requeued && rejectedServiceScheduler.pendingCount() == 0);

    // Backend rejection is not a clean yield and is never automatically requeued.
    FakeExecutor backendExecutor;
    assert(backendExecutor.initialize() && backendExecutor.addThread(77));
    backendExecutor.plan(77, ExitKind::InvalidRequest);
    Scheduler backendScheduler(backendExecutor);
    assert(backendScheduler.enqueueReadyThread(77));
    step = backendScheduler.runNextSliceWithServices(10);
    assert(step.disposition == Disposition::BackendRejected);
    assert(!step.requeued && backendScheduler.pendingCount() == 0);

    // A blocked service parks only its caller; a peer continues to execute.
    // A condition signal supplies the wake event, and the scheduler owns the
    // one-time Blocked -> Ready -> queued transition.
    FakeExecutor wakeExecutor;
    assert(wakeExecutor.initialize());
    assert(wakeExecutor.addThread(101));
    assert(wakeExecutor.addThread(102));
    wakeExecutor.plan(101, ExitKind::SupervisorCall, 0x14);
    wakeExecutor.plan(101, ExitKind::SliceBudgetExhausted);
    wakeExecutor.plan(101, ExitKind::SupervisorCall, 0x0A);
    wakeExecutor.plan(102, ExitKind::SupervisorCall, 0);
    wakeExecutor.plan(102, ExitKind::SupervisorCall, 0x0A);
    Scheduler wakeScheduler(wakeExecutor);
    assert(wakeScheduler.enqueueReadyThread(101));
    assert(wakeScheduler.enqueueReadyThread(102));

    step = wakeScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::ThreadBlocked);
    assert(step.serviceDisposition == SvcDisposition::Blocked);
    assert(step.threadId == 101 && !step.requeued);
    assert(wakeScheduler.pendingCount() == 1 && !wakeScheduler.contains(101));
    FakeExecutor::ThreadRecord blockedRecord{};
    assert(wakeExecutor.thread(101, blockedRecord));
    assert(blockedRecord.state == FakeExecutor::Session::ThreadState::Blocked);
    assert(blockedRecord.context.x[0] == 0xBEEF);

    step = wakeScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::CooperativeYield);
    assert(step.threadId == 102 && step.requeued);
    assert(wakeExecutor.thread(101, blockedRecord));
    assert(blockedRecord.state == FakeExecutor::Session::ThreadState::Blocked);
    step = wakeScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::ThreadExited);
    assert(step.threadId == 102 && !step.requeued);
    assert(wakeScheduler.pendingCount() == 0);
    assert(wakeScheduler.runNextSliceWithServices(50).disposition == Disposition::Idle);

    peanuts::runtime::CooperativeSyncDomain conditionDomain;
    assert(conditionDomain.lockMutex(501, 101) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(conditionDomain.waitCondition(502, 501, 101));
    assert(conditionDomain.isBlocked(101));
    const auto conditionWake = conditionDomain.signalCondition(502);
    assert(conditionWake.ok && conditionWake.threadId == 101);
    assert(!conditionDomain.isBlocked(101));

    // Simulate an executor refusing the transition once. The scheduler must
    // roll back the reserved queue slot and leave the thread Blocked.
    wakeExecutor.rejectNextResumeForTest();
    const auto pendingBeforeRejectedWake = wakeScheduler.pendingCount();
    assert(!wakeScheduler.wakeBlockedThread(conditionWake.threadId));
    assert(wakeScheduler.pendingCount() == pendingBeforeRejectedWake);
    assert(wakeExecutor.thread(101, blockedRecord));
    assert(blockedRecord.state == FakeExecutor::Session::ThreadState::Blocked);

    assert(wakeScheduler.wakeBlockedThread(conditionWake.threadId));
    assert(wakeScheduler.contains(101) && wakeScheduler.pendingCount() == 1);
    FakeExecutor::ThreadRecord resumedRecord{};
    assert(wakeExecutor.thread(101, resumedRecord));
    assert(resumedRecord.state == FakeExecutor::Session::ThreadState::Ready);
    assert(resumedRecord.context.x[0] == 0xBEEF);
    assert(!wakeScheduler.wakeBlockedThread(conditionWake.threadId));
    assert(!wakeScheduler.wakeBlockedThread(999));
    assert(conditionDomain.unlockMutex(501, 101).ok);

    step = wakeScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::SliceBudgetYield);
    assert(step.threadId == 101 && step.requeued);
    assert(wakeExecutor.thread(101, resumedRecord));
    assert(resumedRecord.context.x[0] == 0xBEEF);
    step = wakeScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::ThreadExited);
    assert(step.threadId == 101 && !step.requeued);
    assert(wakeScheduler.pendingCount() == 0);
    assert(wakeExecutor.thread(101, resumedRecord));
    assert(resumedRecord.state == FakeExecutor::Session::ThreadState::Exited);
    assert(resumedRecord.context.x[0] == 0xBEEF);

    // Process exit while a peer is Blocked retires both blocked and Ready
    // records, clears the queue, and makes all later wake attempts fail.
    FakeExecutor blockedStopExecutor;
    assert(blockedStopExecutor.initialize());
    assert(blockedStopExecutor.addThread(201));
    assert(blockedStopExecutor.addThread(202));
    assert(blockedStopExecutor.addThread(203));
    blockedStopExecutor.plan(201, ExitKind::SupervisorCall, 0x14);
    blockedStopExecutor.plan(202, ExitKind::SupervisorCall, 0x07);
    Scheduler blockedStopScheduler(blockedStopExecutor);
    assert(blockedStopScheduler.enqueueReadyThread(201));
    assert(blockedStopScheduler.enqueueReadyThread(202));
    assert(blockedStopScheduler.enqueueReadyThread(203));
    step = blockedStopScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::ThreadBlocked);
    assert(blockedStopScheduler.pendingCount() == 2);
    step = blockedStopScheduler.runNextSliceWithServices(50);
    assert(step.disposition == Disposition::ProcessStopped);
    assert(step.serviceDisposition == SvcDisposition::ProcessExit);
    assert(blockedStopScheduler.pendingCount() == 0);
    FakeExecutor::ThreadRecord stopBlocked{}, stopCaller{}, stopReady{};
    assert(blockedStopExecutor.thread(201, stopBlocked));
    assert(blockedStopExecutor.thread(202, stopCaller));
    assert(blockedStopExecutor.thread(203, stopReady));
    assert(stopBlocked.state == FakeExecutor::Session::ThreadState::Exited);
    assert(stopCaller.state == FakeExecutor::Session::ThreadState::Exited);
    assert(stopReady.state == FakeExecutor::Session::ThreadState::Exited);
    assert(!blockedStopScheduler.wakeBlockedThread(201));
    assert(!blockedStopScheduler.wakeBlockedThread(203));

    // Phase 1.06: FIFO mutex handoff events are admitted by the scheduler
    // exactly once, and each handoff moves ownership before guest resumption.
    FakeExecutor mutexExecutor;
    assert(mutexExecutor.initialize());
    assert(mutexExecutor.addThread(301));
    assert(mutexExecutor.addThread(302));
    assert(mutexExecutor.addThread(303));
    mutexExecutor.plan(302, ExitKind::SupervisorCall, 0x14);
    mutexExecutor.plan(302, ExitKind::SupervisorCall, 0x0A);
    mutexExecutor.plan(303, ExitKind::SupervisorCall, 0x14);
    mutexExecutor.plan(303, ExitKind::SupervisorCall, 0x0A);
    Scheduler mutexScheduler(mutexExecutor);
    peanuts::runtime::CooperativeSyncDomain mutexDomain;
    // The mutex owner is deliberately not a ready-queue candidate here:
    // unlock is injected as the synchronization event under test.
    assert(mutexScheduler.enqueueReadyThread(302));
    assert(mutexScheduler.enqueueReadyThread(303));
    step = mutexScheduler.runNextSliceWithServices(50, &mutexDomain);
    assert(step.disposition == Disposition::ThreadBlocked && step.threadId == 302);
    step = mutexScheduler.runNextSliceWithServices(50, &mutexDomain);
    assert(step.disposition == Disposition::ThreadBlocked && step.threadId == 303);
    assert(mutexScheduler.pendingCount() == 0);
    assert(mutexDomain.lockMutex(601, 301) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(mutexDomain.lockMutex(601, 302) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    assert(mutexDomain.lockMutex(601, 303) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    assert(mutexDomain.mutexWaiterCount(601) == 2);

    // Releasing owner 301 hands ownership to the first waiter (302).
    assert(mutexScheduler.unlockMutexAndWake(mutexDomain, 601, 301));
    assert(mutexDomain.mutexOwner(601) == 302 && !mutexDomain.isBlocked(302));
    assert(mutexScheduler.contains(302) && mutexScheduler.pendingCount() == 1);
    assert(!mutexScheduler.wakeBlockedThread(302));

    // Thread 302 exits while owning the mutex. The scheduler's normal
    // thread-retirement path must hand it to the next FIFO waiter (303).
    step = mutexScheduler.runNextSliceWithServices(50, &mutexDomain);
    assert(step.disposition == Disposition::ThreadExited && step.threadId == 302);
    assert(mutexDomain.mutexOwner(601) == 303 && !mutexDomain.isBlocked(303));
    assert(mutexScheduler.contains(303) && mutexScheduler.pendingCount() == 1);
    step = mutexScheduler.runNextSliceWithServices(50, &mutexDomain);
    assert(step.disposition == Disposition::ThreadExited && step.threadId == 303);
    assert(mutexScheduler.pendingCount() == 0);
    assert(mutexDomain.mutexOwner(601) == 0);
    assert(!mutexDomain.isBlocked(302) && !mutexDomain.isBlocked(303));

    // Condition signal while the mutex is held must not make the waiter Ready.
    // The later mutex release is the actual scheduler wakeup point.
    FakeExecutor conditionExecutor;
    assert(conditionExecutor.initialize() && conditionExecutor.addThread(401));
    conditionExecutor.plan(401, ExitKind::SupervisorCall, 0x14);
    conditionExecutor.plan(401, ExitKind::SliceBudgetExhausted);
    conditionExecutor.plan(401, ExitKind::SupervisorCall, 0x0A);
    Scheduler conditionScheduler(conditionExecutor);
    peanuts::runtime::CooperativeSyncDomain syncConditionDomain;
    assert(conditionScheduler.enqueueReadyThread(401));
    step = conditionScheduler.runNextSliceWithServices(50, &syncConditionDomain);
    assert(step.disposition == Disposition::ThreadBlocked && step.threadId == 401);
    assert(syncConditionDomain.lockMutex(701, 401) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(conditionScheduler.waitConditionAndWake(syncConditionDomain, 702, 701, 401));
    assert(syncConditionDomain.isBlocked(401));
    assert(syncConditionDomain.lockMutex(701, 402) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(conditionScheduler.signalConditionAndWake(syncConditionDomain, 702));
    assert(syncConditionDomain.isBlocked(401));
    assert(conditionScheduler.pendingCount() == 0);
    assert(syncConditionDomain.mutexWaiterCount(701) == 1);
    assert(conditionScheduler.unlockMutexAndWake(syncConditionDomain, 701, 402));
    assert(conditionScheduler.contains(401) && conditionScheduler.pendingCount() == 1);
    assert(!conditionScheduler.wakeBlockedThread(401));
    step = conditionScheduler.runNextSliceWithServices(50, &syncConditionDomain);
    assert(step.disposition == Disposition::SliceBudgetYield && step.threadId == 401);
    step = conditionScheduler.runNextSliceWithServices(50, &syncConditionDomain);
    assert(step.disposition == Disposition::ThreadExited && step.threadId == 401);
    assert(syncConditionDomain.mutexOwner(701) == 0);
    assert(!syncConditionDomain.isBlocked(401));

    // waitCondition releases the associated mutex. If that release hands
    // it to a mutex waiter, the scheduler must admit that peer immediately;
    // the condition waiter itself stays blocked until its own reacquisition.
    FakeExecutor conditionReleaseExecutor;
    assert(conditionReleaseExecutor.initialize());
    assert(conditionReleaseExecutor.addThread(411));
    assert(conditionReleaseExecutor.addThread(412));
    conditionReleaseExecutor.plan(411, ExitKind::SupervisorCall, 0x14);
    conditionReleaseExecutor.plan(411, ExitKind::SupervisorCall, 0x0A);
    conditionReleaseExecutor.plan(412, ExitKind::SupervisorCall, 0x14);
    conditionReleaseExecutor.plan(412, ExitKind::SupervisorCall, 0x0A);
    Scheduler conditionReleaseScheduler(conditionReleaseExecutor);
    peanuts::runtime::CooperativeSyncDomain conditionReleaseDomain;
    assert(conditionReleaseScheduler.enqueueReadyThread(411));
    assert(conditionReleaseScheduler.enqueueReadyThread(412));
    step = conditionReleaseScheduler.runNextSliceWithServices(50, &conditionReleaseDomain);
    assert(step.disposition == Disposition::ThreadBlocked && step.threadId == 411);
    step = conditionReleaseScheduler.runNextSliceWithServices(50, &conditionReleaseDomain);
    assert(step.disposition == Disposition::ThreadBlocked && step.threadId == 412);
    assert(conditionReleaseDomain.lockMutex(711, 411) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(conditionReleaseDomain.lockMutex(711, 412) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    assert(conditionReleaseScheduler.waitConditionAndWake(
        conditionReleaseDomain, 712, 711, 411));
    assert(conditionReleaseDomain.mutexOwner(711) == 412);
    assert(conditionReleaseScheduler.contains(412) &&
           conditionReleaseScheduler.pendingCount() == 1);
    assert(conditionReleaseDomain.isBlocked(411));
    assert(conditionReleaseScheduler.signalConditionAndWake(conditionReleaseDomain, 712));
    assert(conditionReleaseDomain.isBlocked(411));
    assert(conditionReleaseScheduler.unlockMutexAndWake(conditionReleaseDomain, 711, 412));
    assert(conditionReleaseScheduler.contains(411) &&
           conditionReleaseScheduler.contains(412) &&
           conditionReleaseScheduler.pendingCount() == 2);
    step = conditionReleaseScheduler.runNextSliceWithServices(50, &conditionReleaseDomain);
    assert(step.disposition == Disposition::ThreadExited && step.threadId == 412);
    step = conditionReleaseScheduler.runNextSliceWithServices(50, &conditionReleaseDomain);
    assert(step.disposition == Disposition::ThreadExited && step.threadId == 411);
    assert(conditionReleaseDomain.mutexOwner(711) == 0);
    assert(conditionReleaseDomain.conditionWaiterCount(712) == 0);
    assert(conditionReleaseDomain.mutexWaiterCount(711) == 0);

    // Cancelling a condition wait while another thread owns its mutex does
    // not wake it prematurely; it joins the mutex's FIFO reacquisition queue.
    FakeExecutor cancelConditionExecutor;
    assert(cancelConditionExecutor.initialize());
    assert(cancelConditionExecutor.addThread(421));
    cancelConditionExecutor.plan(421, ExitKind::SupervisorCall, 0x14);
    Scheduler cancelConditionScheduler(cancelConditionExecutor);
    peanuts::runtime::CooperativeSyncDomain cancelConditionDomain;
    assert(cancelConditionScheduler.enqueueReadyThread(421));
    step = cancelConditionScheduler.runNextSliceWithServices(50, &cancelConditionDomain);
    assert(step.disposition == Disposition::ThreadBlocked && step.threadId == 421);
    assert(cancelConditionDomain.lockMutex(721, 421) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(cancelConditionDomain.waitCondition(722, 721, 421));
    assert(cancelConditionDomain.lockMutex(721, 422) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(cancelConditionScheduler.cancelConditionWaitAndWake(cancelConditionDomain, 722, 421));
    assert(cancelConditionDomain.isBlocked(421));
    assert(!cancelConditionScheduler.contains(421));
    assert(cancelConditionDomain.mutexWaiterCount(721) == 1);
    assert(cancelConditionScheduler.unlockMutexAndWake(cancelConditionDomain, 721, 422));
    assert(cancelConditionScheduler.contains(421) && cancelConditionScheduler.pendingCount() == 1);
    assert(!cancelConditionDomain.isBlocked(421));

    // Terminating an owner cancels its registrations and hands the owned mutex
    // to the first still-blocked waiter. Terminating that newly resumed waiter
    // hands ownership to the next waiter and cleans its queue entry.
    FakeExecutor cancelExecutor;
    assert(cancelExecutor.initialize());
    assert(cancelExecutor.addThread(501));
    assert(cancelExecutor.addThread(502));
    assert(cancelExecutor.addThread(503));
    cancelExecutor.plan(501, ExitKind::SliceBudgetExhausted);
    cancelExecutor.plan(502, ExitKind::SupervisorCall, 0x14);
    cancelExecutor.plan(503, ExitKind::SupervisorCall, 0x14);
    Scheduler cancelScheduler(cancelExecutor);
    peanuts::runtime::CooperativeSyncDomain cancelDomain;
    assert(cancelScheduler.enqueueReadyThread(501));
    assert(cancelScheduler.enqueueReadyThread(502));
    assert(cancelScheduler.enqueueReadyThread(503));
    step = cancelScheduler.runNextSliceWithServices(50, &cancelDomain);
    assert(step.disposition == Disposition::SliceBudgetYield && step.threadId == 501);
    step = cancelScheduler.runNextSliceWithServices(50, &cancelDomain);
    assert(step.disposition == Disposition::ThreadBlocked && step.threadId == 502);
    step = cancelScheduler.runNextSliceWithServices(50, &cancelDomain);
    assert(step.disposition == Disposition::ThreadBlocked && step.threadId == 503);
    assert(cancelDomain.lockMutex(801, 501) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(cancelDomain.lockMutex(801, 502) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    assert(cancelDomain.lockMutex(801, 503) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    FakeExecutor::ThreadRecord cancelOwner{}, cancelFirst{}, cancelSecond{};
    // A thread terminating while still waiting is removed from the FIFO queue
    // without releasing the lock or waking an unrelated waiter.
    assert(cancelScheduler.terminateThreadWithSync(cancelDomain, 502));
    assert(cancelExecutor.thread(502, cancelFirst));
    assert(cancelFirst.state == FakeExecutor::Session::ThreadState::Exited);
    assert(cancelDomain.mutexOwner(801) == 501);
    assert(cancelDomain.mutexWaiterCount(801) == 1);
    assert(cancelScheduler.pendingCount() == 1 && cancelScheduler.contains(501));
    // Terminating the mutex owner then hands the lock to the next surviving FIFO waiter.
    assert(cancelScheduler.terminateThreadWithSync(cancelDomain, 501));
    assert(cancelExecutor.thread(501, cancelOwner));
    assert(cancelOwner.state == FakeExecutor::Session::ThreadState::Exited);
    assert(cancelExecutor.thread(503, cancelSecond));
    assert(cancelSecond.state == FakeExecutor::Session::ThreadState::Ready);
    assert(cancelDomain.mutexOwner(801) == 503);
    assert(cancelScheduler.contains(503) && cancelScheduler.pendingCount() == 1);
    assert(!cancelDomain.isBlocked(502) && !cancelDomain.isBlocked(503));

    // Process exit clears all synchronization objects and wait registrations,
    // including a condition waiter that had been parked outside the ready queue.
    FakeExecutor syncStopExecutor;
    assert(syncStopExecutor.initialize());
    assert(syncStopExecutor.addThread(601));
    assert(syncStopExecutor.addThread(602));
    syncStopExecutor.plan(601, ExitKind::SupervisorCall, 0x14);
    syncStopExecutor.plan(602, ExitKind::SupervisorCall, 0x07);
    Scheduler syncStopScheduler(syncStopExecutor);
    peanuts::runtime::CooperativeSyncDomain syncStopDomain;
    assert(syncStopScheduler.enqueueReadyThread(601));
    assert(syncStopScheduler.enqueueReadyThread(602));
    step = syncStopScheduler.runNextSliceWithServices(50, &syncStopDomain);
    assert(step.disposition == Disposition::ThreadBlocked);
    assert(syncStopDomain.lockMutex(901, 601) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(syncStopDomain.waitCondition(902, 901, 601));
    assert(syncStopDomain.conditionWaiterCount(902) == 1);
    step = syncStopScheduler.runNextSliceWithServices(50, &syncStopDomain);
    assert(step.disposition == Disposition::ProcessStopped);
    assert(syncStopDomain.conditionWaiterCount(902) == 0);
    assert(syncStopDomain.mutexOwner(901) == 0);
    assert(!syncStopDomain.isBlocked(601));

    // Retry-queue fairness uses end operations only, retaining FIFO order
    // while multiple failed reaps rotate across scheduler turns.
    {
        RetryableReapExecutor multiReapExecutor;
        assert(multiReapExecutor.initialize());
        constexpr size_t reapCount = 2;
        constexpr uint64_t reapBase = 0xF001;
        for (size_t i = 0; i < reapCount; ++i) {
            assert(multiReapExecutor.addThread(reapBase + i));
            multiReapExecutor.plan(reapBase + i, ExitKind::SupervisorCall, 0x0A);
        }
        multiReapExecutor.failNextReapAttemptsForTest(5);
        using MultiReapScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<RetryableReapExecutor>;
        MultiReapScheduler multiReapScheduler(multiReapExecutor);
        for (size_t i = 0; i < reapCount; ++i)
            assert(multiReapScheduler.enqueueReadyThread(reapBase + i));

        auto multiReapStep = multiReapScheduler.runNextSliceWithServices(50);
        assert(multiReapStep.disposition ==
               MultiReapScheduler::Disposition::ThreadReapPending);
        assert(multiReapStep.threadId == reapBase);
        multiReapStep = multiReapScheduler.runNextSliceWithServices(50);
        assert(multiReapStep.disposition ==
               MultiReapScheduler::Disposition::ThreadReapPending);
        assert(multiReapStep.threadId == reapBase + 1);
        assert(multiReapScheduler.pendingReapCount() == reapCount);

        multiReapStep = multiReapScheduler.runNextSlice(50);
        assert(multiReapStep.disposition ==
               MultiReapScheduler::Disposition::ThreadReapPending);
        assert(multiReapStep.threadId == reapBase);
        assert(multiReapScheduler.pendingReapCount() == reapCount);

        multiReapStep = multiReapScheduler.runNextSlice(50);
        assert(multiReapStep.disposition == MultiReapScheduler::Disposition::Idle);
        assert(multiReapScheduler.pendingReapCount() == 0);
        assert((multiReapExecutor.reapAttemptOrderForTesting() ==
                std::vector<uint64_t>{reapBase, reapBase, reapBase + 1,
                                      reapBase, reapBase + 1,
                                      reapBase, reapBase + 1}));
    }

    // Multiple deferred synchronization wakes rotate in FIFO order without
    // shifting the queue and remain bounded across consecutive retry turns.
    {
        FakeExecutor multiWakeExecutor;
        assert(multiWakeExecutor.initialize());
        constexpr size_t wakeCount = 3;
        constexpr uint64_t wakeBase = 0xF100;
        constexpr uint64_t mutexBase = 0xF200;
        constexpr uint64_t ownerBase = 0xF300;
        using MultiWakeScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
        MultiWakeScheduler multiWakeScheduler(multiWakeExecutor);
        for (size_t i = 0; i < wakeCount; ++i) {
            assert(multiWakeExecutor.addThread(wakeBase + i));
            multiWakeExecutor.plan(wakeBase + i, ExitKind::SupervisorCall, 0x14);
            multiWakeExecutor.plan(wakeBase + i, ExitKind::SliceBudgetExhausted);
            assert(multiWakeScheduler.enqueueReadyThread(wakeBase + i));
        }
        for (size_t i = 0; i < wakeCount; ++i) {
            const auto blockedStep = multiWakeScheduler.runNextSliceWithServices(50);
            assert(blockedStep.disposition == MultiWakeScheduler::Disposition::ThreadBlocked);
            assert(blockedStep.threadId == wakeBase + i);
        }

        peanuts::runtime::CooperativeSyncDomain multiWakeSync;
        multiWakeExecutor.rejectNextResumeAttemptsForTest(wakeCount * 3);
        for (size_t i = 0; i < wakeCount; ++i) {
            assert(multiWakeSync.lockMutex(mutexBase + i, ownerBase + i) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
            assert(multiWakeSync.lockMutex(mutexBase + i, wakeBase + i) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
            assert(multiWakeScheduler.unlockMutexAndWake(
                multiWakeSync, mutexBase + i, ownerBase + i));
        }
        assert(multiWakeScheduler.pendingSyncWakeCount() == wakeCount);
        assert(multiWakeScheduler.pendingSyncWakeQueueEntryCountForTesting() == wakeCount);

        auto multiWakeStep = multiWakeScheduler.runNextSlice(50);
        assert(multiWakeStep.disposition ==
               MultiWakeScheduler::Disposition::ThreadWakePending);
        assert(multiWakeStep.threadId == wakeBase);
        assert(multiWakeScheduler.pendingSyncWakeCount() == wakeCount);
        assert(multiWakeScheduler.pendingSyncWakeQueueEntryCountForTesting() == wakeCount);

        multiWakeStep = multiWakeScheduler.runNextSlice(50);
        assert(multiWakeStep.disposition ==
               MultiWakeScheduler::Disposition::ThreadWakePending);
        assert(multiWakeStep.threadId == wakeBase);
        assert(multiWakeScheduler.pendingSyncWakeCount() == wakeCount);

        multiWakeStep = multiWakeScheduler.runNextSlice(50);
        assert(multiWakeStep.disposition == MultiWakeScheduler::Disposition::SliceBudgetYield);
        assert(multiWakeStep.threadId == wakeBase);
        assert(multiWakeScheduler.pendingSyncWakeCount() == 0);
        assert(multiWakeScheduler.pendingSyncWakeQueueEntryCountForTesting() == 0);
        assert(multiWakeScheduler.pendingCount() == wakeCount);
    }

    // Retry backlogs are processed with a fixed per-turn quota. Remaining
    // items keep FIFO order across turns while guest execution remains responsive.
    {
        using BudgetReapScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<RetryableReapExecutor>;
        RetryableReapExecutor budgetReapExecutor;
        assert(budgetReapExecutor.initialize());
        constexpr size_t retryBudget =
            BudgetReapScheduler::kMaxPendingReapRetriesPerTurn;
        constexpr size_t reapCount = retryBudget * 2 + 3;
        constexpr uint64_t reapBase = 0xF500;
        for (size_t i = 0; i < reapCount; ++i) {
            assert(budgetReapExecutor.addThread(reapBase + i));
            budgetReapExecutor.plan(reapBase + i, ExitKind::SupervisorCall, 0x0A);
        }
        budgetReapExecutor.failNextReapAttemptsForTest(10000);
        BudgetReapScheduler budgetReapScheduler(budgetReapExecutor);
        for (size_t i = 0; i < reapCount; ++i)
            assert(budgetReapScheduler.enqueueReadyThread(reapBase + i));
        for (size_t i = 0; i < reapCount; ++i) {
            const auto reapStep = budgetReapScheduler.runNextSliceWithServices(50);
            assert(reapStep.disposition ==
                   BudgetReapScheduler::Disposition::ThreadReapPending);
        }
        assert(budgetReapScheduler.pendingReapCount() == reapCount);

        const size_t attemptsBefore =
            budgetReapExecutor.reapAttemptOrderForTesting().size();
        budgetReapExecutor.failNextReapAttemptsForTest(retryBudget);
        const auto boundedReapStep = budgetReapScheduler.runNextSlice(50);
        assert(boundedReapStep.disposition ==
               BudgetReapScheduler::Disposition::ThreadReapPending);
        assert(budgetReapExecutor.reapAttemptOrderForTesting().size() -
                   attemptsBefore == retryBudget);
        assert(budgetReapScheduler.pendingReapCount() == reapCount);
    }

    {
        using BudgetWakeScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
        FakeExecutor budgetWakeExecutor;
        assert(budgetWakeExecutor.initialize());
        constexpr size_t retryBudget =
            BudgetWakeScheduler::kMaxPendingSyncWakeRetriesPerTurn;
        constexpr size_t wakeCount = retryBudget * 2 + 3;
        constexpr uint64_t wakeBase = 0xF600;
        constexpr uint64_t mutexBase = 0xF700;
        constexpr uint64_t ownerBase = 0xF800;
        BudgetWakeScheduler budgetWakeScheduler(budgetWakeExecutor);
        for (size_t i = 0; i < wakeCount; ++i) {
            assert(budgetWakeExecutor.addThread(wakeBase + i));
            budgetWakeExecutor.plan(wakeBase + i, ExitKind::SupervisorCall, 0x14);
            budgetWakeExecutor.plan(wakeBase + i, ExitKind::SliceBudgetExhausted);
            assert(budgetWakeScheduler.enqueueReadyThread(wakeBase + i));
        }
        for (size_t i = 0; i < wakeCount; ++i) {
            const auto blockStep = budgetWakeScheduler.runNextSliceWithServices(50);
            assert(blockStep.disposition == BudgetWakeScheduler::Disposition::ThreadBlocked);
        }

        peanuts::runtime::CooperativeSyncDomain budgetWakeSync;
        budgetWakeExecutor.rejectNextResumeAttemptsForTest(wakeCount);
        for (size_t i = 0; i < wakeCount; ++i) {
            assert(budgetWakeSync.lockMutex(mutexBase + i, ownerBase + i) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
            assert(budgetWakeSync.lockMutex(mutexBase + i, wakeBase + i) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
            assert(budgetWakeScheduler.unlockMutexAndWake(
                budgetWakeSync, mutexBase + i, ownerBase + i));
        }
        assert(budgetWakeScheduler.pendingSyncWakeCount() == wakeCount);
        // Failed immediate admissions must roll back their just-appended queue
        // entries rather than leave one stale ready ticket per failed wake.
        assert(budgetWakeScheduler.readyQueueEntryCountForTesting() == 0);

        budgetWakeExecutor.rejectNextResumeAttemptsForTest(retryBudget);
        const auto boundedWakeStep = budgetWakeScheduler.runNextSlice(50);
        assert(boundedWakeStep.disposition ==
               BudgetWakeScheduler::Disposition::ThreadWakePending);
        assert(budgetWakeScheduler.pendingSyncWakeCount() == wakeCount);
        assert(budgetWakeScheduler.readyQueueEntryCountForTesting() == 0);

        const auto nextWakeStep = budgetWakeScheduler.runNextSlice(50);
        assert(nextWakeStep.disposition ==
               BudgetWakeScheduler::Disposition::SliceBudgetYield);
        assert(budgetWakeScheduler.pendingSyncWakeCount() == wakeCount - retryBudget);
        assert(budgetWakeScheduler.pendingCount() == retryBudget);
    }

    // Large deferred-wake cancellation backlogs are cleaned in bounded
    // FIFO chunks; the live wake behind them is not lost or starved.
    {
        using StaleWakeScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
        FakeExecutor staleWakeBacklogExecutor;
        assert(staleWakeBacklogExecutor.initialize());
        constexpr size_t staleWakeCount =
            StaleWakeScheduler::kMaxStaleSyncWakeEntriesPerTurn * 2 + 3;
        constexpr uint64_t staleWakeBase = 0xE300;
        constexpr uint64_t staleMutexBase = 0xE400;
        constexpr uint64_t staleOwnerBase = 0xE500;
        StaleWakeScheduler staleWakeBacklogScheduler(staleWakeBacklogExecutor);
        peanuts::runtime::CooperativeSyncDomain staleWakeBacklogSync;

        for (size_t i = 0; i < staleWakeCount; ++i) {
            assert(staleWakeBacklogExecutor.addThread(staleWakeBase + i));
            staleWakeBacklogExecutor.plan(staleWakeBase + i, ExitKind::SupervisorCall, 0x14);
            staleWakeBacklogExecutor.plan(staleWakeBase + i, ExitKind::SliceBudgetExhausted);
            assert(staleWakeBacklogScheduler.enqueueReadyThread(staleWakeBase + i));
        }
        for (size_t i = 0; i < staleWakeCount; ++i) {
            const auto blockStep = staleWakeBacklogScheduler.runNextSliceWithServices(50);
            assert(blockStep.disposition == StaleWakeScheduler::Disposition::ThreadBlocked);
        }

        staleWakeBacklogExecutor.rejectNextResumeAttemptsForTest(staleWakeCount + 1);
        for (size_t i = 0; i < staleWakeCount; ++i) {
            assert(staleWakeBacklogSync.lockMutex(
                       staleMutexBase + i, staleOwnerBase + i) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
            assert(staleWakeBacklogSync.lockMutex(
                       staleMutexBase + i, staleWakeBase + i) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
            assert(staleWakeBacklogScheduler.unlockMutexAndWake(
                staleWakeBacklogSync, staleMutexBase + i, staleOwnerBase + i));
        }
        assert(staleWakeBacklogScheduler.pendingSyncWakeCount() == staleWakeCount);

        for (size_t i = 0; i < staleWakeCount; ++i)
            assert(staleWakeBacklogScheduler.terminateThreadWithSync(
                staleWakeBacklogSync, staleWakeBase + i));
        assert(staleWakeBacklogScheduler.pendingSyncWakeCount() == 0);
        assert(staleWakeBacklogScheduler.pendingSyncWakeQueueEntryCountForTesting() ==
               staleWakeCount);

        constexpr uint64_t liveWake = 0xE600;
        assert(staleWakeBacklogExecutor.addThread(liveWake));
        staleWakeBacklogExecutor.plan(liveWake, ExitKind::SupervisorCall, 0x14);
        staleWakeBacklogExecutor.plan(liveWake, ExitKind::SliceBudgetExhausted);
        assert(staleWakeBacklogScheduler.enqueueReadyThread(liveWake));
        auto liveBlock = staleWakeBacklogScheduler.runNextSliceWithServices(50);
        assert(liveBlock.disposition == StaleWakeScheduler::Disposition::ThreadBlocked);
        assert(staleWakeBacklogScheduler.pendingSyncWakeQueueEntryCountForTesting() ==
               staleWakeCount -
                   StaleWakeScheduler::kMaxStaleSyncWakeEntriesPerTurn);
        assert(staleWakeBacklogSync.lockMutex(0xE700, 0xE701) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        assert(staleWakeBacklogSync.lockMutex(0xE700, liveWake) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
        staleWakeBacklogExecutor.rejectNextResumeAttemptsForTest(1);
        assert(staleWakeBacklogScheduler.unlockMutexAndWake(
            staleWakeBacklogSync, 0xE700, 0xE701));
        assert(staleWakeBacklogScheduler.pendingSyncWakeCount() == 1);
        assert(staleWakeBacklogScheduler.pendingSyncWakeQueueEntryCountForTesting() ==
               staleWakeCount + 1 -
                   StaleWakeScheduler::kMaxStaleSyncWakeEntriesPerTurn);

        auto cleanupStep = staleWakeBacklogScheduler.runNextSlice(50);
        assert(cleanupStep.disposition ==
               StaleWakeScheduler::Disposition::QueueMaintenancePending);
        assert(staleWakeBacklogScheduler.pendingSyncWakeQueueEntryCountForTesting() ==
               staleWakeCount + 1 -
                   StaleWakeScheduler::kMaxStaleSyncWakeEntriesPerTurn * 2);
        cleanupStep = staleWakeBacklogScheduler.runNextSlice(50);
        assert(cleanupStep.disposition ==
               StaleWakeScheduler::Disposition::SliceBudgetYield);
        assert(cleanupStep.threadId == liveWake);
        assert(staleWakeBacklogScheduler.pendingSyncWakeCount() == 0);
        assert(staleWakeBacklogScheduler.pendingSyncWakeQueueEntryCountForTesting() == 0);
    }

    // A large set of tickets whose thread records are no longer runnable is
    // also bounded: lifecycle-stale entries count against the same visit quota.
    {
        constexpr size_t staleCount =
            Scheduler::kMaxReadyQueueEntriesVisitedPerTurn * 2 + 3;
        constexpr uint64_t staleBase = 0xE900;
        FakeExecutor lifecycleStaleExecutor;
        assert(lifecycleStaleExecutor.initialize());
        Scheduler lifecycleStaleScheduler(lifecycleStaleExecutor);
        for (size_t i = 0; i < staleCount; ++i) {
            assert(lifecycleStaleExecutor.addThread(staleBase + i));
            assert(lifecycleStaleScheduler.enqueueReadyThread(staleBase + i));
        }
        for (size_t i = 0; i < staleCount; ++i)
            assert(lifecycleStaleExecutor.session().terminateThread(staleBase + i));

        auto staleStep = lifecycleStaleScheduler.runNextSlice(50);
        assert(staleStep.disposition == Disposition::QueueMaintenancePending);
        assert(lifecycleStaleScheduler.pendingCount() ==
               staleCount - Scheduler::kMaxReadyQueueEntriesVisitedPerTurn);
        assert(lifecycleStaleScheduler.readyQueueEntryCountForTesting() ==
               staleCount - Scheduler::kMaxReadyQueueEntriesVisitedPerTurn);

        staleStep = lifecycleStaleScheduler.runNextSlice(50);
        assert(staleStep.disposition == Disposition::QueueMaintenancePending);
        assert(lifecycleStaleScheduler.pendingCount() == 3);
        assert(lifecycleStaleScheduler.readyQueueEntryCountForTesting() == 3);

        staleStep = lifecycleStaleScheduler.runNextSlice(50);
        assert(staleStep.disposition == Disposition::Idle);
        assert(lifecycleStaleScheduler.pendingCount() == 0);
        assert(lifecycleStaleScheduler.readyQueueEntryCountForTesting() == 0);
        assert(lifecycleStaleExecutor.executionOrder().empty());
    }

    // A single terminated stale entry is skipped without executing guest code.
    FakeExecutor staleExecutor;
    assert(staleExecutor.initialize() && staleExecutor.addThread(7));
    Scheduler staleScheduler(staleExecutor);
    assert(staleScheduler.enqueueReadyThread(7));
    assert(staleExecutor.session().terminateThread(7));
    step = staleScheduler.runNextSlice(10);
    assert(step.disposition == Disposition::Idle);
    assert(step.threadId == 0 && staleScheduler.pendingCount() == 0);
    assert(staleExecutor.executionOrder().empty());


    // A temporarily unavailable TLS reap must not monopolize a scheduler
    // turn. The failed thread stays Exited and queued for retry while a Ready
    // peer continues to receive bounded slices; a later turn drains the reap.
    RetryableReapExecutor reapFairnessExecutor;
    assert(reapFairnessExecutor.initialize());
    assert(reapFairnessExecutor.addThread(801));
    assert(reapFairnessExecutor.addThread(802));
    reapFairnessExecutor.plan(801, ExitKind::SupervisorCall, 0x0A);
    reapFairnessExecutor.plan(802, ExitKind::SliceBudgetExhausted);
    reapFairnessExecutor.failNextReapAttemptsForTest(2);
    using ReapScheduler =
        peanuts::runtime::GuestRoundRobinScheduler<RetryableReapExecutor>;
    ReapScheduler reapFairnessScheduler(reapFairnessExecutor);
    assert(reapFairnessScheduler.enqueueReadyThread(801));
    assert(reapFairnessScheduler.enqueueReadyThread(802));

    auto reapStep = reapFairnessScheduler.runNextSliceWithServices(50);
    assert(reapStep.disposition == ReapScheduler::Disposition::ThreadReapPending);
    assert(reapStep.threadId == 801);
    assert(reapFairnessScheduler.pendingReapCount() == 1);
    RetryableReapExecutor::ThreadRecord pendingRecord{};
    assert(reapFairnessExecutor.thread(801, pendingRecord));
    assert(pendingRecord.state == RetryableReapExecutor::Session::ThreadState::Exited);

    reapStep = reapFairnessScheduler.runNextSlice(50);
    assert(reapStep.disposition == ReapScheduler::Disposition::SliceBudgetYield);
    assert(reapStep.threadId == 802 && reapStep.requeued);
    assert(reapFairnessScheduler.pendingReapCount() == 1);
    assert(reapFairnessScheduler.contains(802));

    reapStep = reapFairnessScheduler.runNextSlice(50);
    assert(reapStep.disposition == ReapScheduler::Disposition::SliceBudgetYield);
    assert(reapStep.threadId == 802 && reapStep.requeued);
    assert(reapFairnessScheduler.pendingReapCount() == 0);
    assert(!reapFairnessExecutor.thread(801, pendingRecord));
    assert((reapFairnessExecutor.executionOrder() ==
            std::vector<uint64_t>{801, 802, 802}));


    // Phase 1.47: condition queues are reclaimed as soon as their final
    // waiter is signaled. Exercise many waiters, including cancellation after
    // signaling while they are queued to reacquire the associated mutex.
    {
        peanuts::runtime::CooperativeSyncDomain conditionStress;
        constexpr uint64_t conditionId = 0xA100;
        constexpr uint64_t conditionMutex = 0xA200;
        constexpr uint64_t conditionHolder = 0xAFFF;
        constexpr uint64_t conditionThreadBase = 0xA300;
        constexpr size_t conditionStressCount = 8;

        for (size_t i = 0; i < conditionStressCount; ++i) {
            const uint64_t threadId = conditionThreadBase + i;
            assert(conditionStress.lockMutex(conditionMutex, threadId) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
            assert(conditionStress.waitCondition(conditionId, conditionMutex, threadId));
            assert(conditionStress.isBlocked(threadId));
            assert(conditionStress.conditionWaiterCount(conditionId) == i + 1);
        }
        assert(conditionStress.conditionEntryCountForTesting() == 1);
        assert(conditionStress.lockMutex(conditionMutex, conditionHolder) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);

        // Signaling moves waiters into the mutex reacquisition queue. They must
        // remain blocked until ownership is handed to them.
        for (size_t i = 0; i < conditionStressCount; ++i) {
            const auto wake = conditionStress.signalCondition(conditionId);
            assert(wake.ok && wake.threadId == 0);
        }
        assert(conditionStress.conditionWaiterCount(conditionId) == 0);
        assert(conditionStress.conditionEntryCountForTesting() == 0);
        assert(conditionStress.mutexWaiterCount(conditionMutex) == conditionStressCount);

        // Remove two signaled waiters from the mutex queue. Their termination
        // must not disturb FIFO order among the remaining condition waiters.
        for (const size_t index : {size_t{2}, size_t{5}}) {
            const uint64_t threadId = conditionThreadBase + index;
            const auto cancelled = conditionStress.terminateThread(threadId);
            assert(cancelled.ok && cancelled.awakenedThreads.empty());
            assert(!conditionStress.isBlocked(threadId));
        }
        assert(conditionStress.mutexWaiterCount(conditionMutex) == conditionStressCount - 2);

        auto wake = conditionStress.unlockMutex(conditionMutex, conditionHolder);
        assert(wake.ok && wake.threadId == conditionThreadBase);
        assert(conditionStress.mutexOwner(conditionMutex) == conditionThreadBase);
        assert(!conditionStress.isBlocked(conditionThreadBase));

        // Terminating each newly handed-off owner must hand the lock to the
        // next surviving waiter, without duplicates or stale blocked entries.
        const std::array<size_t, 5> survivingOrder{{0, 1, 3, 4, 6}};
        uint64_t currentOwner = conditionThreadBase;
        for (size_t i = 0; i < survivingOrder.size(); ++i) {
            assert(currentOwner == conditionThreadBase + survivingOrder[i]);
            const auto terminated = conditionStress.terminateThread(currentOwner);
            assert(terminated.ok);
            if (i + 1 < survivingOrder.size()) {
                assert(terminated.awakenedThreads.size() == 1);
                const uint64_t expectedNext =
                    conditionThreadBase + survivingOrder[i + 1];
                assert(terminated.awakenedThreads.front() == expectedNext);
                currentOwner = expectedNext;
                assert(conditionStress.mutexOwner(conditionMutex) == expectedNext);
                assert(!conditionStress.isBlocked(expectedNext));
            } else {
                assert(terminated.awakenedThreads.size() == 1);
                assert(terminated.awakenedThreads.front() == conditionThreadBase + 7);
                currentOwner = conditionThreadBase + 7;
                assert(conditionStress.mutexOwner(conditionMutex) == currentOwner);
            }
        }
        const auto finalTermination = conditionStress.terminateThread(currentOwner);
        assert(finalTermination.ok && finalTermination.awakenedThreads.empty());
        assert(conditionStress.mutexOwner(conditionMutex) == 0);
        assert(conditionStress.mutexWaiterCount(conditionMutex) == 0);
        assert(conditionStress.conditionEntryCountForTesting() == 0);
        for (size_t i = 0; i < conditionStressCount; ++i)
            assert(!conditionStress.isBlocked(conditionThreadBase + i));
    }

    // A longer wait-for chain must reject a cycle at its final edge. Removing
    // an intermediate waiter must immediately break the dependency chain so
    // a formerly cyclic request is accepted as a normal blocked wait.
    {
        peanuts::runtime::CooperativeSyncDomain deadlockStress;
        constexpr size_t chainCount = 8;
        constexpr uint64_t threadBase = 0xB000;
        constexpr uint64_t mutexBase = 0xB100;

        for (size_t i = 0; i < chainCount; ++i) {
            assert(deadlockStress.lockMutex(mutexBase + i, threadBase + i) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        }
        for (size_t i = 1; i < chainCount; ++i) {
            assert(deadlockStress.lockMutex(mutexBase + i - 1, threadBase + i) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
        }
        assert(deadlockStress.lockMutex(mutexBase + chainCount - 1, threadBase) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Deadlock);
        assert(!deadlockStress.isBlocked(threadBase));

        // Thread 3 is waiting on mutex 2 while owning mutex 3. Its termination
        // removes the wait edge and hands mutex 3 directly to thread 4.
        const auto terminated = deadlockStress.terminateThread(threadBase + 3);
        assert(terminated.ok && terminated.awakenedThreads.size() == 1);
        assert(terminated.awakenedThreads.front() == threadBase + 4);
        assert(!deadlockStress.isBlocked(threadBase + 3));
        assert(deadlockStress.mutexOwner(mutexBase + 3) == threadBase + 4);
        assert(deadlockStress.mutexWaiterCount(mutexBase + 2) == 0);

        assert(deadlockStress.lockMutex(mutexBase + chainCount - 1, threadBase) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
        assert(deadlockStress.isBlocked(threadBase));
        deadlockStress.reset();
    }


    // Phase 1.48: reclaim idle mutex state after unlock and owner termination.
    // One-shot IDs must not cause the process-local mutex map to grow forever.
    {
        peanuts::runtime::CooperativeSyncDomain mutexReclamation;
        constexpr size_t oneShotMutexCount = 128;
        constexpr uint64_t mutexBase = 0xC000;
        constexpr uint64_t threadBase = 0xC200;
        for (size_t i = 0; i < oneShotMutexCount; ++i) {
            const uint64_t mutexId = mutexBase + i;
            const uint64_t threadId = threadBase + i;
            assert(mutexReclamation.lockMutex(mutexId, threadId) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
            assert(mutexReclamation.mutexEntryCountForTesting() == 1);
            const auto unlocked = mutexReclamation.unlockMutex(mutexId, threadId);
            assert(unlocked.ok && unlocked.threadId == 0);
            assert(mutexReclamation.mutexOwner(mutexId) == 0);
            assert(mutexReclamation.mutexWaiterCount(mutexId) == 0);
            assert(mutexReclamation.mutexEntryCountForTesting() == 0);
        }

        // Terminating the final owner must also reclaim an otherwise idle mutex.
        assert(mutexReclamation.lockMutex(mutexBase, threadBase) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        const auto terminated = mutexReclamation.terminateThread(threadBase);
        assert(terminated.ok && terminated.awakenedThreads.empty());
        assert(mutexReclamation.mutexEntryCountForTesting() == 0);

        // A condition waiter may outlive the empty mutex record created when
        // waitCondition releases ownership. Signaling must recreate the mutex
        // and reacquire it for that waiter without losing the condition wait.
        assert(mutexReclamation.lockMutex(mutexBase + 1, threadBase + 1) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        assert(mutexReclamation.waitCondition(mutexBase + 2, mutexBase + 1,
                                              threadBase + 1));
        assert(mutexReclamation.mutexEntryCountForTesting() == 0);
        assert(mutexReclamation.conditionWaiterCount(mutexBase + 2) == 1);
        const auto signaled = mutexReclamation.signalCondition(mutexBase + 2);
        assert(signaled.ok && signaled.threadId == threadBase + 1);
        assert(mutexReclamation.mutexOwner(mutexBase + 1) == threadBase + 1);
        assert(mutexReclamation.mutexEntryCountForTesting() == 1);
        const auto conditionUnlock =
            mutexReclamation.unlockMutex(mutexBase + 1, threadBase + 1);
        assert(conditionUnlock.ok && conditionUnlock.threadId == 0);
        assert(mutexReclamation.mutexEntryCountForTesting() == 0);
    }


    // Phase 1.49: a sync-domain handoff must not lose its scheduler wake when
    // the executor temporarily rejects Blocked -> Ready. The saved wake is
    // retried on a later bounded scheduler turn.
    {
        using SyncWakeScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
        FakeExecutor retryConditionExecutor;
        assert(retryConditionExecutor.initialize());
        assert(retryConditionExecutor.addThread(901));
        retryConditionExecutor.plan(901, ExitKind::SupervisorCall, 0x14);
        retryConditionExecutor.plan(901, ExitKind::SliceBudgetExhausted);
        SyncWakeScheduler retryConditionScheduler(retryConditionExecutor);
        assert(retryConditionScheduler.enqueueReadyThread(901));
        auto wakeStep = retryConditionScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::ThreadBlocked);
        // The fake dispatcher blocks this service and returns its explicit
        // blocked disposition at the service boundary.
        FakeExecutor::ThreadRecord blocked{};
        assert(retryConditionExecutor.thread(901, blocked));
        assert(blocked.state == FakeExecutor::Session::ThreadState::Blocked);

        peanuts::runtime::CooperativeSyncDomain conditionSync;
        assert(conditionSync.lockMutex(0xD100, 901) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        assert(conditionSync.waitCondition(0xD200, 0xD100, 901));
        retryConditionExecutor.rejectNextResumeForTest();
        assert(retryConditionScheduler.signalConditionAndWake(conditionSync, 0xD200));
        assert(conditionSync.mutexOwner(0xD100) == 901);
        assert(!conditionSync.isBlocked(901));
        assert(retryConditionScheduler.pendingSyncWakeCount() == 1);
        assert(retryConditionExecutor.thread(901, blocked));
        assert(blocked.state == FakeExecutor::Session::ThreadState::Blocked);

        wakeStep = retryConditionScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::SliceBudgetYield);
        assert(wakeStep.threadId == 901);
        assert(retryConditionScheduler.pendingSyncWakeCount() == 0);
        assert(retryConditionScheduler.contains(901));
        assert(retryConditionScheduler.pendingCount() == 1);
        assert(conditionSync.unlockMutex(0xD100, 901).ok);
    }

    // Mutex unlock handoff uses the same retry path. Ownership remains with
    // the designated waiter while its guest context is still blocked.
    {
        using SyncWakeScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
        FakeExecutor retryMutexExecutor;
        assert(retryMutexExecutor.initialize());
        assert(retryMutexExecutor.addThread(902));
        retryMutexExecutor.plan(902, ExitKind::SupervisorCall, 0x14);
        retryMutexExecutor.plan(902, ExitKind::SliceBudgetExhausted);
        SyncWakeScheduler retryMutexScheduler(retryMutexExecutor);
        assert(retryMutexScheduler.enqueueReadyThread(902));
        auto wakeStep = retryMutexScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::ThreadBlocked);

        peanuts::runtime::CooperativeSyncDomain mutexSync;
        assert(mutexSync.lockMutex(0xD300, 0xD3FF) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        assert(mutexSync.lockMutex(0xD300, 902) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
        retryMutexExecutor.rejectNextResumeForTest();
        assert(retryMutexScheduler.unlockMutexAndWake(mutexSync, 0xD300, 0xD3FF));
        assert(mutexSync.mutexOwner(0xD300) == 902);
        assert(!mutexSync.isBlocked(902));
        assert(retryMutexScheduler.pendingSyncWakeCount() == 1);
        wakeStep = retryMutexScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::SliceBudgetYield);
        assert(wakeStep.threadId == 902);
        assert(retryMutexScheduler.pendingSyncWakeCount() == 0);
    }

    // Thread termination can hand mutex ownership to another waiter. A failed
    // wake for that newly selected owner must be retained just like unlock.
    {
        using SyncWakeScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
        FakeExecutor terminateWakeExecutor;
        assert(terminateWakeExecutor.initialize());
        assert(terminateWakeExecutor.addThread(903));
        assert(terminateWakeExecutor.addThread(904));
        terminateWakeExecutor.plan(904, ExitKind::SupervisorCall, 0x14);
        terminateWakeExecutor.plan(904, ExitKind::SliceBudgetExhausted);
        SyncWakeScheduler terminateWakeScheduler(terminateWakeExecutor);
        assert(terminateWakeScheduler.enqueueReadyThread(903));
        assert(terminateWakeScheduler.enqueueReadyThread(904));
        auto wakeStep = terminateWakeScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::SliceBudgetYield);
        wakeStep = terminateWakeScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::ThreadBlocked);

        peanuts::runtime::CooperativeSyncDomain terminateSync;
        assert(terminateSync.lockMutex(0xD400, 903) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        assert(terminateSync.lockMutex(0xD400, 904) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
        terminateWakeExecutor.rejectNextResumeForTest();
        assert(terminateWakeScheduler.terminateThreadWithSync(terminateSync, 903));
        assert(terminateSync.mutexOwner(0xD400) == 904);
        assert(!terminateSync.isBlocked(904));
        assert(terminateWakeScheduler.pendingSyncWakeCount() == 1);
        wakeStep = terminateWakeScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::SliceBudgetYield);
        assert(wakeStep.threadId == 904);
        assert(terminateWakeScheduler.pendingSyncWakeCount() == 0);
    }


    // A waiter terminated before its deferred wake is retried must have that
    // pending notification removed, preventing stale IDs from being resumed.
    {
        using SyncWakeScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
        FakeExecutor staleWakeExecutor;
        assert(staleWakeExecutor.initialize());
        assert(staleWakeExecutor.addThread(905));
        staleWakeExecutor.plan(905, ExitKind::SupervisorCall, 0x14);
        SyncWakeScheduler staleWakeScheduler(staleWakeExecutor);
        assert(staleWakeScheduler.enqueueReadyThread(905));
        auto wakeStep = staleWakeScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::ThreadBlocked);

        peanuts::runtime::CooperativeSyncDomain staleWakeSync;
        assert(staleWakeSync.lockMutex(0xD500, 905) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        assert(staleWakeSync.waitCondition(0xD501, 0xD500, 905));
        staleWakeExecutor.rejectNextResumeForTest();
        assert(staleWakeScheduler.signalConditionAndWake(staleWakeSync, 0xD501));
        assert(staleWakeScheduler.pendingSyncWakeCount() == 1);
        assert(staleWakeScheduler.pendingSyncWakeQueueEntryCountForTesting() == 1);

        assert(staleWakeScheduler.terminateThreadWithSync(staleWakeSync, 905));
        assert(staleWakeScheduler.pendingSyncWakeCount() == 0);
        assert(staleWakeSync.mutexOwner(0xD500) == 0);
        wakeStep = staleWakeScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::Idle);
        assert(staleWakeScheduler.pendingSyncWakeQueueEntryCountForTesting() == 0);
    }


    // Repeated transient failures with no runnable peer must not be reported as
    // Idle. The scheduler exposes a pending-wake disposition until retry works.
    {
        using SyncWakeScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
        FakeExecutor repeatedFailureExecutor;
        assert(repeatedFailureExecutor.initialize());
        assert(repeatedFailureExecutor.addThread(906));
        repeatedFailureExecutor.plan(906, ExitKind::SupervisorCall, 0x14);
        repeatedFailureExecutor.plan(906, ExitKind::SliceBudgetExhausted);
        SyncWakeScheduler repeatedFailureScheduler(repeatedFailureExecutor);
        assert(repeatedFailureScheduler.enqueueReadyThread(906));
        auto wakeStep = repeatedFailureScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::ThreadBlocked);

        peanuts::runtime::CooperativeSyncDomain repeatedFailureSync;
        assert(repeatedFailureSync.lockMutex(0xD600, 0xD6FF) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        assert(repeatedFailureSync.lockMutex(0xD600, 906) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
        repeatedFailureExecutor.rejectNextResumeAttemptsForTest(2);
        assert(repeatedFailureScheduler.unlockMutexAndWake(
            repeatedFailureSync, 0xD600, 0xD6FF));
        assert(repeatedFailureScheduler.pendingSyncWakeCount() == 1);

        wakeStep = repeatedFailureScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::ThreadWakePending);
        assert(wakeStep.threadId == 906);
        assert(repeatedFailureScheduler.pendingSyncWakeCount() == 1);

        wakeStep = repeatedFailureScheduler.runNextSliceWithServices(50);
        assert(wakeStep.disposition == SyncWakeScheduler::Disposition::SliceBudgetYield);
        assert(wakeStep.threadId == 906);
        assert(repeatedFailureScheduler.pendingSyncWakeCount() == 0);
    }

    // Long mixed lifecycle stress: block, hand off mutex ownership, defer
    // transient wake failures, cancel a subset, retry wakes, then terminate
    // everyone while reap and stale-ticket backlogs coexist. Audit structural
    // queue invariants throughout, not only at the final empty state.
    {
        using StressExecutor = RetryableReapExecutor;
        using StressScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<StressExecutor>;
        StressExecutor stressExecutor;
        assert(stressExecutor.initialize());
        StressScheduler stressScheduler(stressExecutor);
        peanuts::runtime::CooperativeSyncDomain stressSync;

        constexpr size_t stressCount = 96;
        constexpr size_t initiallyDeferred = 48;
        constexpr size_t initiallyTerminated = 12;
        constexpr uint64_t stressThreadBase = 0x12000;
        constexpr uint64_t stressMutexBase = 0x22000;
        constexpr uint64_t stressOwnerBase = 0x32000;
        auto audit = [&]() {
            const auto report = stressScheduler.queueInvariantReportForTesting();
            assert(report.readyQueueConsistent);
            assert(report.pendingSyncWakeQueueConsistent);
            assert(report.pendingReapQueueConsistent);
            assert(report.ok());
        };

        for (size_t i = 0; i < stressCount; ++i) {
            const uint64_t threadId = stressThreadBase + i;
            assert(stressExecutor.addThread(threadId));
            stressExecutor.plan(threadId, ExitKind::SupervisorCall, 0x14);
            stressExecutor.plan(threadId, ExitKind::SliceBudgetExhausted);
            assert(stressScheduler.enqueueReadyThread(threadId));
            if ((i % 8) == 7) audit();
        }
        audit();

        for (size_t i = 0; i < stressCount; ++i) {
            const auto step = stressScheduler.runNextSliceWithServices(50);
            assert(step.disposition == StressScheduler::Disposition::ThreadBlocked);
            assert(step.threadId == stressThreadBase + i);
            if ((i % 8) == 7) audit();
        }
        assert(stressScheduler.pendingCount() == 0);
        audit();

        // The first half of mutex handoffs fail resume admission and enter the
        // deferred-wake FIFO; later handoffs are admitted immediately.
        stressExecutor.rejectNextResumeAttemptsForTest(initiallyDeferred);
        for (size_t i = 0; i < stressCount; ++i) {
            const uint64_t threadId = stressThreadBase + i;
            const uint64_t mutexId = stressMutexBase + i;
            const uint64_t ownerId = stressOwnerBase + i;
            assert(stressSync.lockMutex(mutexId, ownerId) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
            assert(stressSync.lockMutex(mutexId, threadId) ==
                   peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
            assert(stressScheduler.unlockMutexAndWake(stressSync, mutexId, ownerId));
            if ((i % 8) == 7) audit();
        }
        assert(stressScheduler.pendingSyncWakeCount() == initiallyDeferred);
        assert(stressScheduler.pendingSyncWakeQueueEntryCountForTesting() ==
               initiallyDeferred);
        audit();

        // Cancel a prefix of deferred wakes before their first retry. This
        // leaves stale wake tickets in front of live entries and creates failed
        // reap records at the same time.
        stressExecutor.failNextReapAttemptsForTest(initiallyTerminated - 4);
        for (size_t i = 0; i < initiallyTerminated; ++i) {
            assert(stressScheduler.terminateThreadWithSync(
                stressSync, stressThreadBase + i));
            if ((i % 4) == 3) audit();
        }
        assert(stressScheduler.pendingSyncWakeCount() ==
               initiallyDeferred - initiallyTerminated);
        assert(stressScheduler.pendingReapCount() == initiallyTerminated - 4);
        assert(stressScheduler.pendingSyncWakeQueueEntryCountForTesting() ==
               initiallyDeferred);
        audit();

        // Repeated turns retry at most eight live wakes each, clean stale wake
        // tickets incrementally, and still grant one ordinary guest slice.
        size_t wakeRetryTurns = 0;
        while (stressScheduler.pendingSyncWakeCount() != 0 &&
               wakeRetryTurns < 8) {
            const auto step = stressScheduler.runNextSliceWithServices(50);
            assert(step.disposition == StressScheduler::Disposition::SliceBudgetYield);
            assert(step.threadId >= stressThreadBase + initiallyTerminated);
            ++wakeRetryTurns;
            audit();
        }
        assert(stressScheduler.pendingSyncWakeCount() == 0);
        assert(stressScheduler.pendingSyncWakeQueueEntryCountForTesting() == 0);
        assert(wakeRetryTurns >= 4);
        audit();

        // A second wave of termination interleaves ready-ticket invalidation
        // with a larger deferred-reap backlog.
        constexpr size_t secondWaveReapFailures = 32;
        stressExecutor.failNextReapAttemptsForTest(secondWaveReapFailures);
        for (size_t i = initiallyTerminated; i < stressCount; ++i) {
            assert(stressScheduler.terminateThreadWithSync(
                stressSync, stressThreadBase + i));
            if ((i % 8) == 7) audit();
        }
        assert(stressScheduler.pendingCount() == 0);
        assert(stressScheduler.pendingReapCount() == secondWaveReapFailures);
        assert(stressScheduler.readyQueueEntryCountForTesting() >=
               stressCount - initiallyTerminated);
        audit();

        // Bounded maintenance drains all three queues without executing stale
        // guest threads or reporting Idle while cleanup/reclamation is pending.
        size_t maintenanceTurns = 0;
        while ((stressScheduler.readyQueueEntryCountForTesting() != 0 ||
                stressScheduler.pendingSyncWakeQueueEntryCountForTesting() != 0 ||
                stressScheduler.pendingReapCount() != 0) &&
               maintenanceTurns < 16) {
            const auto step = stressScheduler.runNextSliceWithServices(50);
            assert(step.disposition ==
                       StressScheduler::Disposition::QueueMaintenancePending ||
                   step.disposition ==
                       StressScheduler::Disposition::ThreadReapPending ||
                   step.disposition == StressScheduler::Disposition::Idle);
            assert(step.threadId == 0);
            ++maintenanceTurns;
            audit();
        }
        assert(maintenanceTurns > 0 && maintenanceTurns < 16);
        assert(stressScheduler.pendingCount() == 0);
        assert(stressScheduler.pendingReapCount() == 0);
        assert(stressScheduler.pendingSyncWakeCount() == 0);
        assert(stressScheduler.readyQueueEntryCountForTesting() == 0);
        assert(stressScheduler.pendingSyncWakeQueueEntryCountForTesting() == 0);
        assert(stressExecutor.session().liveThreadCount() == 0);
        assert(stressExecutor.executionOrder().size() == stressCount + wakeRetryTurns);
        audit();

        stressScheduler.clear();
        audit();
    }

    // Phase 1.58: a scheduler must not carry queued work across executor reset.
    // Thread IDs restart with a new process, so every old queue/index must be
    // invalidated before those numbers can refer to new guest threads.
    {
        using ResetExecutor = RetryableReapExecutor;
        using ResetScheduler =
            peanuts::runtime::GuestRoundRobinScheduler<ResetExecutor>;
        ResetExecutor resetExecutor;
        assert(resetExecutor.initialize());
        constexpr uint64_t resetThreadA = 0x15800;
        constexpr uint64_t resetThreadB = 0x15801;
        constexpr uint64_t resetThreadC = 0x15802;
        assert(resetExecutor.addThread(resetThreadA));
        assert(resetExecutor.addThread(resetThreadB));
        assert(resetExecutor.addThread(resetThreadC));
        resetExecutor.plan(resetThreadA, ExitKind::SupervisorCall, 0x14);
        resetExecutor.plan(resetThreadC, ExitKind::ExplicitStop);

        ResetScheduler resetScheduler(resetExecutor);
        assert(resetScheduler.enqueueReadyThread(resetThreadA));
        assert(resetScheduler.enqueueReadyThread(resetThreadB));
        assert(resetScheduler.enqueueReadyThread(resetThreadC));
        auto resetStep = resetScheduler.runNextSliceWithServices(50);
        assert(resetStep.disposition == ResetScheduler::Disposition::ThreadBlocked);
        assert(resetStep.threadId == resetThreadA);
        assert(resetScheduler.contains(resetThreadB));
        assert(resetScheduler.contains(resetThreadC));

        peanuts::runtime::CooperativeSyncDomain resetSync;
        constexpr uint64_t resetMutex = 0x15810;
        constexpr uint64_t resetOwner = 0x15811;
        assert(resetSync.lockMutex(resetMutex, resetOwner) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        assert(resetSync.lockMutex(resetMutex, resetThreadA) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
        resetExecutor.rejectNextResumeForTest();
        assert(resetScheduler.unlockMutexAndWake(resetSync, resetMutex, resetOwner));
        assert(resetScheduler.pendingSyncWakeCount() == 1);

        resetExecutor.failNextReapAttemptsForTest(1);
        assert(resetScheduler.terminateThreadWithSync(resetSync, resetThreadB));
        assert(resetScheduler.pendingReapCount() == 1);
        assert(resetScheduler.contains(resetThreadC));
        assert(resetScheduler.queueInvariantReportForTesting().ok());

        const size_t oldExecutionCount = resetExecutor.executionOrder().size();
        assert(oldExecutionCount == 1);
        resetExecutor.session().reset();
        assert(resetExecutor.initialize());
        assert(resetExecutor.addThread(resetThreadA));
        assert(resetExecutor.addThread(resetThreadB));
        assert(resetExecutor.addThread(resetThreadC));

        // The first service-aware scheduler boundary notices the new generation,
        // clears every old queue, and resets the old process's sync model.
        resetStep = resetScheduler.runNextSliceWithServices(50, &resetSync);
        assert(resetStep.disposition == ResetScheduler::Disposition::Idle);
        assert(resetExecutor.executionOrder().size() == oldExecutionCount);
        assert(resetScheduler.pendingCount() == 0);
        assert(resetScheduler.pendingReapCount() == 0);
        assert(resetScheduler.pendingSyncWakeCount() == 0);
        assert(resetScheduler.readyQueueEntryCountForTesting() == 0);
        assert(resetScheduler.pendingSyncWakeQueueEntryCountForTesting() == 0);
        assert(resetScheduler.queueInvariantReportForTesting().ok());

        ResetExecutor::ThreadRecord freshRecord{};
        assert(resetExecutor.thread(resetThreadC, freshRecord));
        assert(freshRecord.state == ResetExecutor::Session::ThreadState::Ready);
        assert(resetSync.mutexOwner(resetMutex) == 0);

        // A reused ID runs only after explicit admission in the new process.
        assert(resetScheduler.enqueueReadyThread(resetThreadC));
        resetStep = resetScheduler.runNextSliceWithServices(50, &resetSync);
        assert(resetStep.disposition == ResetScheduler::Disposition::ThreadExited);
        assert(resetStep.threadId == resetThreadC);
    }

    return 0;
}
