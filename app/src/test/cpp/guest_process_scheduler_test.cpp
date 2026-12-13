#include "guest_process_scheduler.h"
#include "cooperative_sync_domain.h"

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
        if (exit.svcNumber == 0x15) {
            peanuts::cpu::A64ThreadState child{};
            child.pc = 0x5000;
            child.sp = 0x9000;
            if (!session_.addThread(1202, child))
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            return {GuestSvcDisposition::Handled, exit.svcNumber};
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
    const Session& session() const { return session_; }
    bool resumeThread(uint64_t id) {
        if (rejectNextResume_) {
            rejectNextResume_ = false;
            return false;
        }
        return session_.resumeThread(id);
    }
    void rejectNextResumeForTest() { rejectNextResume_ = true; }
    bool terminateThread(uint64_t id) { return session_.terminateThread(id); }

private:
    Session session_;
    std::unordered_map<uint64_t, std::deque<peanuts::cpu::ExitRecord>> plans_;
    std::vector<uint64_t> executionOrder_;
    bool rejectNextResume_ = false;

};

// Executor variant that exposes the scheduler's optional reap hook and can
// inject transient failures without changing the base scheduler test fixture.
class RetryableReapExecutor final : public FakeExecutor {
public:
    void failNextReapAttemptsForTest(size_t count) {
        reapFailuresRemaining_ = count;
    }

    bool reapExitedThread(uint64_t id) {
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

    std::vector<uint64_t> exitedThreadIds() const {
        return session().exitedThreadIds();
    }

private:
    size_t reapFailuresRemaining_ = 0;
};

class ReadyListFakeExecutor final : public FakeExecutor {
public:
    std::vector<uint64_t> readyThreadIds() const {
        return session().readyThreadIds();
    }
};

int main() {
    using Scheduler = peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
    using Disposition = Scheduler::Disposition;
    using ExitKind = peanuts::cpu::ExitKind;
    using SvcDisposition = peanuts::cpu::GuestSvcDisposition;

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


    // Repeated direct executor terminations must not leave obsolete deferred
    // wake IDs occupying the fixed-capacity retry list. Exercise more than the
    // list capacity without a scheduler turn between handoffs.
    FakeExecutor staleDeferredWakeExecutor;
    assert(staleDeferredWakeExecutor.initialize());
    Scheduler staleDeferredWakeScheduler(staleDeferredWakeExecutor);
    peanuts::runtime::CooperativeSyncDomain staleDeferredWakeDomain;
    for (uint64_t i = 0; i < 64; ++i) {
        const uint64_t owner = 20000 + (i * 2);
        const uint64_t waiter = owner + 1;
        const uint64_t mutex = 30000 + i;
        assert(staleDeferredWakeExecutor.addThread(owner));
        assert(staleDeferredWakeExecutor.addThread(waiter));
        assert(staleDeferredWakeExecutor.session().startThread(waiter));
        assert(staleDeferredWakeExecutor.session().blockThread(waiter));
        assert(staleDeferredWakeDomain.lockMutex(mutex, owner) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
        assert(staleDeferredWakeDomain.lockMutex(mutex, waiter) ==
               peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
        staleDeferredWakeScheduler.failNextReadyQueueAdmissionsForTesting(1);
        assert(staleDeferredWakeScheduler.unlockMutexAndWake(
            staleDeferredWakeDomain, mutex, owner));
        assert(staleDeferredWakeScheduler.pendingWakeCount() == 1);
        const auto retired = staleDeferredWakeDomain.terminateThread(waiter);
        assert(retired.ok);
        assert(staleDeferredWakeExecutor.terminateThread(waiter));
        assert(staleDeferredWakeExecutor.terminateThread(owner));
    }

    const uint64_t liveWakeOwner = 22000;
    const uint64_t liveWakeWaiter = 22001;
    assert(staleDeferredWakeExecutor.addThread(liveWakeOwner));
    assert(staleDeferredWakeExecutor.addThread(liveWakeWaiter));
    assert(staleDeferredWakeExecutor.session().startThread(liveWakeWaiter));
    assert(staleDeferredWakeExecutor.session().blockThread(liveWakeWaiter));
    assert(staleDeferredWakeDomain.lockMutex(31000, liveWakeOwner) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(staleDeferredWakeDomain.lockMutex(31000, liveWakeWaiter) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    staleDeferredWakeScheduler.failNextReadyQueueAdmissionsForTesting(1);
    assert(staleDeferredWakeScheduler.unlockMutexAndWake(
        staleDeferredWakeDomain, 31000, liveWakeOwner));
    assert(staleDeferredWakeScheduler.pendingWakeCount() == 1);
    const auto recoveredStaleWake = staleDeferredWakeScheduler.runNextSlice(25);
    assert(recoveredStaleWake.disposition == Disposition::SliceBudgetYield);
    assert(recoveredStaleWake.threadId == liveWakeWaiter);
    assert(staleDeferredWakeScheduler.pendingWakeCount() == 0);

    // A terminated stale entry is skipped without executing guest code.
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

    // If the scheduler cannot allocate a retry-queue entry after a failed TLS
    // reap, it must reconstruct the missing entry from authoritative Exited
    // session state on a later turn instead of losing the cleanup retry.
    RetryableReapExecutor reapAdmissionExecutor;
    assert(reapAdmissionExecutor.initialize());
    assert(reapAdmissionExecutor.addThread(803));
    reapAdmissionExecutor.plan(803, ExitKind::SupervisorCall, 0x0A);
    reapAdmissionExecutor.failNextReapAttemptsForTest(2);
    ReapScheduler reapAdmissionScheduler(reapAdmissionExecutor);
    assert(reapAdmissionScheduler.enqueueReadyThread(803));
    reapAdmissionScheduler.failNextPendingReapAdmissionsForTesting(1);
    auto reapAdmissionStep =
        reapAdmissionScheduler.runNextSliceWithServices(50);
    assert(reapAdmissionStep.disposition ==
           ReapScheduler::Disposition::InvariantFailure);
    assert(reapAdmissionScheduler.pendingReapCount() == 0);
    RetryableReapExecutor::ThreadRecord reapAdmissionRecord{};
    assert(reapAdmissionExecutor.thread(803, reapAdmissionRecord));
    assert(reapAdmissionRecord.state ==
           RetryableReapExecutor::Session::ThreadState::Exited);

    reapAdmissionStep = reapAdmissionScheduler.runNextSlice(50);
    assert(reapAdmissionStep.disposition ==
           ReapScheduler::Disposition::ThreadReapPending);
    assert(reapAdmissionScheduler.pendingReapCount() == 1);
    reapAdmissionStep = reapAdmissionScheduler.runNextSlice(50);
    assert(reapAdmissionStep.disposition == ReapScheduler::Disposition::Idle);
    assert(reapAdmissionScheduler.pendingReapCount() == 0);
    assert(!reapAdmissionExecutor.thread(803, reapAdmissionRecord));

    // The session can retain more than 64 Exited records because processor
    // slots are released independently from retryable TLS teardown. Rebuild
    // the complete retry set after repeated queue-admission failures.
    RetryableReapExecutor manyReapExecutor;
    assert(manyReapExecutor.initialize());
    constexpr uint64_t kManyExitedThreads = 80;
    for (uint64_t i = 0; i < kManyExitedThreads; ++i) {
        const uint64_t id = 2000 + i;
        assert(manyReapExecutor.addThread(id));
        manyReapExecutor.plan(id, ExitKind::SupervisorCall, 0x0A);
    }
    manyReapExecutor.failNextReapAttemptsForTest(1000);
    ReapScheduler manyReapScheduler(manyReapExecutor);
    for (uint64_t i = 0; i < kManyExitedThreads; ++i)
        assert(manyReapScheduler.enqueueReadyThread(2000 + i));
    // Every attempted admission fails: once for the original exit and again
    // when later turns reconcile the accumulated authoritative snapshot.
    manyReapScheduler.failNextPendingReapAdmissionsForTesting(
        static_cast<size_t>(kManyExitedThreads * 2 - 1));
    for (uint64_t i = 0; i < kManyExitedThreads; ++i) {
        const auto result = manyReapScheduler.runNextSliceWithServices(50);
        assert(result.disposition == ReapScheduler::Disposition::InvariantFailure);
    }
    assert(manyReapScheduler.pendingReapCount() == 0);
    assert(manyReapExecutor.session().threadCount() == kManyExitedThreads);

    // Recover all 80 IDs from the session snapshot despite the earlier
    // allocation failures. Keep TLS reap temporarily failing so the complete
    // recovered queue can be observed and checked before it is drained.
    manyReapScheduler.failNextPendingReapAdmissionsForTesting(0);
    auto manyReapResult = manyReapScheduler.runNextSlice(50);
    assert(manyReapResult.disposition ==
           ReapScheduler::Disposition::ThreadReapPending);
    assert(manyReapScheduler.pendingReapCount() == kManyExitedThreads);
    manyReapExecutor.failNextReapAttemptsForTest(0);
    manyReapResult = manyReapScheduler.runNextSlice(50);
    assert(manyReapResult.disposition == ReapScheduler::Disposition::Idle);
    assert(manyReapScheduler.pendingReapCount() == 0);
    assert(manyReapExecutor.session().threadCount() == 0);

    // A failed synchronization handoff must not discard the already-exited
    // owner's TLS-reap retry. Model a stale waiter whose executor record is
    // missing: domain ownership transfers, but scheduler wake admission fails.
    RetryableReapExecutor failedHandoffExecutor;
    assert(failedHandoffExecutor.initialize());
    assert(failedHandoffExecutor.addThread(901));
    failedHandoffExecutor.failNextReapAttemptsForTest(1);
    ReapScheduler failedHandoffScheduler(failedHandoffExecutor);
    peanuts::runtime::CooperativeSyncDomain failedHandoffDomain;
    assert(failedHandoffDomain.lockMutex(1001, 901) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(failedHandoffDomain.lockMutex(1001, 999) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    assert(!failedHandoffScheduler.terminateThreadWithSync(
        failedHandoffDomain, 901));
    assert(failedHandoffDomain.mutexOwner(1001) == 999);
    assert(failedHandoffScheduler.pendingReapCount() == 1);
    RetryableReapExecutor::ThreadRecord failedHandoffRecord{};
    assert(failedHandoffExecutor.thread(901, failedHandoffRecord));
    assert(failedHandoffRecord.state ==
           RetryableReapExecutor::Session::ThreadState::Exited);
    const auto failedHandoffRetry = failedHandoffScheduler.runNextSlice(1);
    assert(failedHandoffRetry.disposition == ReapScheduler::Disposition::Idle);
    assert(failedHandoffScheduler.pendingReapCount() == 0);
    assert(!failedHandoffExecutor.thread(901, failedHandoffRecord));

    // An ExitThread SVC can commit executor termination before a sync-domain
    // handoff fails (for example, a stale waiter has no executor record). The
    // scheduler must still retain the exited owner's failed TLS reap for a
    // later turn instead of returning early and orphaning that cleanup.
    RetryableReapExecutor failedSvcHandoffExecutor;
    assert(failedSvcHandoffExecutor.initialize());
    assert(failedSvcHandoffExecutor.addThread(902));
    failedSvcHandoffExecutor.plan(902, ExitKind::SupervisorCall, 0x0A);
    failedSvcHandoffExecutor.failNextReapAttemptsForTest(1);
    ReapScheduler failedSvcHandoffScheduler(failedSvcHandoffExecutor);
    peanuts::runtime::CooperativeSyncDomain failedSvcHandoffDomain;
    assert(failedSvcHandoffDomain.lockMutex(1002, 902) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(failedSvcHandoffDomain.lockMutex(1002, 999) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    assert(failedSvcHandoffScheduler.enqueueReadyThread(902));
    auto failedSvcHandoffStep =
        failedSvcHandoffScheduler.runNextSliceWithServices(
            50, &failedSvcHandoffDomain);
    assert(failedSvcHandoffStep.disposition ==
           ReapScheduler::Disposition::InvariantFailure);
    assert(failedSvcHandoffScheduler.pendingReapCount() == 1);
    RetryableReapExecutor::ThreadRecord failedSvcHandoffRecord{};
    assert(failedSvcHandoffExecutor.thread(902, failedSvcHandoffRecord));
    assert(failedSvcHandoffRecord.state ==
           RetryableReapExecutor::Session::ThreadState::Exited);
    failedSvcHandoffStep = failedSvcHandoffScheduler.runNextSlice(1);
    assert(failedSvcHandoffStep.disposition == ReapScheduler::Disposition::Idle);
    assert(failedSvcHandoffScheduler.pendingReapCount() == 0);
    assert(!failedSvcHandoffExecutor.thread(902, failedSvcHandoffRecord));

    // A sync-domain mutex handoff is committed before the scheduler is
    // allowed to resume the waiter. If ready-queue admission fails once, the
    // waiter must remain tracked and be admitted on the next scheduling turn.
    FakeExecutor deferredWakeExecutor;
    assert(deferredWakeExecutor.initialize());
    assert(deferredWakeExecutor.addThread(1001));
    assert(deferredWakeExecutor.addThread(1002));
    assert(deferredWakeExecutor.session().startThread(1002));
    assert(deferredWakeExecutor.session().blockThread(1002));
    Scheduler deferredWakeScheduler(deferredWakeExecutor);
    peanuts::runtime::CooperativeSyncDomain deferredWakeDomain;
    assert(deferredWakeDomain.lockMutex(1101, 1001) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(deferredWakeDomain.lockMutex(1101, 1002) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    deferredWakeScheduler.failNextReadyQueueAdmissionsForTesting(1);
    assert(deferredWakeScheduler.unlockMutexAndWake(deferredWakeDomain, 1101, 1001));
    assert(deferredWakeDomain.mutexOwner(1101) == 1002);
    assert(deferredWakeDomain.mutexWaiterCount(1101) == 0);
    assert(deferredWakeScheduler.pendingWakeCount() == 1);
    FakeExecutor::ThreadRecord deferredWakeRecord{};
    assert(deferredWakeExecutor.thread(1002, deferredWakeRecord));
    assert(deferredWakeRecord.state == FakeExecutor::Session::ThreadState::Blocked);
    const auto deferredWakeStep = deferredWakeScheduler.runNextSlice(50);
    assert(deferredWakeStep.disposition == Disposition::SliceBudgetYield);
    assert(deferredWakeStep.threadId == 1002 && deferredWakeStep.requeued);
    assert(deferredWakeScheduler.pendingWakeCount() == 0);
    assert(deferredWakeScheduler.contains(1002));
    assert(deferredWakeExecutor.thread(1002, deferredWakeRecord));
    assert(deferredWakeRecord.state == FakeExecutor::Session::ThreadState::Ready);

    // Terminating a thread after its sync-domain handoff was committed but
    // ready-queue admission failed must immediately discard its obsolete
    // deferred wake. Otherwise stale IDs can consume bounded wake capacity
    // while a later mutex handoff needs to defer another waiter.
    FakeExecutor terminatedDeferredWakeExecutor;
    assert(terminatedDeferredWakeExecutor.initialize());
    assert(terminatedDeferredWakeExecutor.addThread(1011));
    assert(terminatedDeferredWakeExecutor.addThread(1012));
    assert(terminatedDeferredWakeExecutor.session().startThread(1012));
    assert(terminatedDeferredWakeExecutor.session().blockThread(1012));
    Scheduler terminatedDeferredWakeScheduler(terminatedDeferredWakeExecutor);
    peanuts::runtime::CooperativeSyncDomain terminatedDeferredWakeDomain;
    assert(terminatedDeferredWakeDomain.lockMutex(1111, 1011) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(terminatedDeferredWakeDomain.lockMutex(1111, 1012) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked);
    terminatedDeferredWakeScheduler.failNextReadyQueueAdmissionsForTesting(1);
    assert(terminatedDeferredWakeScheduler.unlockMutexAndWake(
        terminatedDeferredWakeDomain, 1111, 1011));
    assert(terminatedDeferredWakeScheduler.pendingWakeCount() == 1);
    assert(terminatedDeferredWakeScheduler.terminateThreadWithSync(
        terminatedDeferredWakeDomain, 1012));
    assert(terminatedDeferredWakeScheduler.pendingWakeCount() == 0);
    FakeExecutor::ThreadRecord terminatedDeferredWakeRecord{};
    assert(terminatedDeferredWakeExecutor.thread(1012, terminatedDeferredWakeRecord));
    assert(terminatedDeferredWakeRecord.state ==
           FakeExecutor::Session::ThreadState::Exited);

    // A failed SVC-created-thread queue admission must be retried from
    // authoritative session state on a later scheduler turn. Neither the
    // current thread nor its newly created peer may remain stranded Ready.
    ReadyListFakeExecutor readyAdmissionExecutor;
    assert(readyAdmissionExecutor.initialize());
    assert(readyAdmissionExecutor.addThread(1201));
    using ReadyAdmissionScheduler =
        peanuts::runtime::GuestRoundRobinScheduler<ReadyListFakeExecutor>;
    ReadyAdmissionScheduler readyAdmissionScheduler(readyAdmissionExecutor);
    assert(readyAdmissionScheduler.enqueueReadyThread(1201));
    readyAdmissionExecutor.plan(1201, ExitKind::SupervisorCall, 0x15);
    readyAdmissionScheduler.failNextReadyThreadAdmissionsForTesting(1);
    const auto failedAdmission =
        readyAdmissionScheduler.runNextSliceWithServices(25);
    assert(failedAdmission.disposition ==
           ReadyAdmissionScheduler::Disposition::InvariantFailure);
    assert(readyAdmissionScheduler.pendingCount() == 0);
    FakeExecutor::ThreadRecord readyAdmissionRecord{};
    assert(readyAdmissionExecutor.thread(1201, readyAdmissionRecord));
    assert(readyAdmissionRecord.state ==
           FakeExecutor::Session::ThreadState::Ready);
    assert(readyAdmissionExecutor.thread(1202, readyAdmissionRecord));
    assert(readyAdmissionRecord.state ==
           FakeExecutor::Session::ThreadState::Ready);

    const auto recoveredAdmission =
        readyAdmissionScheduler.runNextSlice(25);
    assert(recoveredAdmission.disposition ==
           ReadyAdmissionScheduler::Disposition::SliceBudgetYield);
    assert(recoveredAdmission.threadId == 1201);
    assert(readyAdmissionScheduler.contains(1202));
    assert(readyAdmissionScheduler.pendingCount() == 2);

    const auto childAdmission =
        readyAdmissionScheduler.runNextSlice(25);
    assert(childAdmission.disposition ==
           ReadyAdmissionScheduler::Disposition::SliceBudgetYield);
    assert(childAdmission.threadId == 1202);


    // Queue allocation failure after a slice-budget yield must not strand the
    // still-Ready guest thread outside the scheduler. Reconciliation recovers
    // it on the next turn.
    ReadyListFakeExecutor sliceYieldRetryExecutor;
    assert(sliceYieldRetryExecutor.initialize());
    assert(sliceYieldRetryExecutor.addThread(1301));
    using ReadyListScheduler =
        peanuts::runtime::GuestRoundRobinScheduler<ReadyListFakeExecutor>;
    ReadyListScheduler sliceYieldRetryScheduler(sliceYieldRetryExecutor);
    assert(sliceYieldRetryScheduler.enqueueReadyThread(1301));
    sliceYieldRetryExecutor.plan(1301, ExitKind::SliceBudgetExhausted);
    sliceYieldRetryScheduler.failNextReadyThreadAdmissionsForTesting(1);
    const auto failedSliceYieldAdmission =
        sliceYieldRetryScheduler.runNextSlice(25);
    assert(failedSliceYieldAdmission.disposition ==
           ReadyListScheduler::Disposition::InvariantFailure);
    assert(sliceYieldRetryScheduler.pendingCount() == 0);
    FakeExecutor::ThreadRecord sliceYieldRecord{};
    assert(sliceYieldRetryExecutor.thread(1301, sliceYieldRecord));
    assert(sliceYieldRecord.state == FakeExecutor::Session::ThreadState::Ready);
    const auto recoveredSliceYield =
        sliceYieldRetryScheduler.runNextSlice(25);
    assert(recoveredSliceYield.disposition ==
           ReadyListScheduler::Disposition::SliceBudgetYield);
    assert(recoveredSliceYield.threadId == 1301 && recoveredSliceYield.requeued);
    assert(sliceYieldRetryScheduler.contains(1301));

    // If a known-ready thread is terminated before its failed requeue is
    // retried, remove the obsolete admission ID immediately instead of keeping
    // a stale entry in the bounded retry list until a future scheduler turn.
    ReadyListFakeExecutor terminatedReadyAdmissionExecutor;
    assert(terminatedReadyAdmissionExecutor.initialize());
    assert(terminatedReadyAdmissionExecutor.addThread(1390));
    ReadyListScheduler terminatedReadyAdmissionScheduler(
        terminatedReadyAdmissionExecutor);
    assert(terminatedReadyAdmissionScheduler.enqueueReadyThread(1390));
    terminatedReadyAdmissionExecutor.plan(1390, ExitKind::SliceBudgetExhausted);
    terminatedReadyAdmissionScheduler.failNextReadyThreadAdmissionsForTesting(1);
    const auto failedTerminatedReadyAdmission =
        terminatedReadyAdmissionScheduler.runNextSlice(25);
    assert(failedTerminatedReadyAdmission.disposition ==
           ReadyListScheduler::Disposition::InvariantFailure);
    assert(terminatedReadyAdmissionScheduler.pendingReadyAdmissionCount() == 1);
    peanuts::runtime::CooperativeSyncDomain terminatedReadyAdmissionDomain;
    assert(terminatedReadyAdmissionDomain.lockMutex(1391, 1390) ==
           peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired);
    assert(terminatedReadyAdmissionScheduler.terminateThreadWithSync(
        terminatedReadyAdmissionDomain, 1390));
    assert(terminatedReadyAdmissionScheduler.pendingReadyAdmissionCount() == 0);
    FakeExecutor::ThreadRecord terminatedReadyAdmissionRecord{};
    assert(terminatedReadyAdmissionExecutor.thread(
        1390, terminatedReadyAdmissionRecord));
    assert(terminatedReadyAdmissionRecord.state ==
           FakeExecutor::Session::ThreadState::Exited);

    // Diagnostic SVC 0 follows the same requeue contract: a failed admission
    // must be retried before that Ready thread can be considered runnable.
    ReadyListFakeExecutor svcZeroRetryExecutor;
    assert(svcZeroRetryExecutor.initialize());
    assert(svcZeroRetryExecutor.addThread(1302));
    ReadyListScheduler svcZeroRetryScheduler(svcZeroRetryExecutor);
    assert(svcZeroRetryScheduler.enqueueReadyThread(1302));
    svcZeroRetryExecutor.plan(1302, ExitKind::SupervisorCall, 0);
    svcZeroRetryScheduler.failNextReadyThreadAdmissionsForTesting(1);
    const auto failedSvcZeroAdmission =
        svcZeroRetryScheduler.runNextSlice(25);
    assert(failedSvcZeroAdmission.disposition ==
           ReadyListScheduler::Disposition::InvariantFailure);
    assert(svcZeroRetryScheduler.pendingCount() == 0);
    FakeExecutor::ThreadRecord svcZeroRecord{};
    assert(svcZeroRetryExecutor.thread(1302, svcZeroRecord));
    assert(svcZeroRecord.state == FakeExecutor::Session::ThreadState::Ready);
    const auto recoveredSvcZero =
        svcZeroRetryScheduler.runNextSlice(25);
    assert(recoveredSvcZero.disposition ==
           ReadyListScheduler::Disposition::SliceBudgetYield);
    assert(recoveredSvcZero.threadId == 1302 && recoveredSvcZero.requeued);
    assert(svcZeroRetryScheduler.contains(1302));


    // The generic scheduler also supports executor adapters without
    // readyThreadIds(). A failed yield requeue must therefore be recovered
    // from fixed pending-ID storage rather than relying only on enumeration.
    FakeExecutor sliceYieldFallbackExecutor;
    assert(sliceYieldFallbackExecutor.initialize());
    assert(sliceYieldFallbackExecutor.addThread(1303));
    Scheduler sliceYieldFallbackScheduler(sliceYieldFallbackExecutor);
    assert(sliceYieldFallbackScheduler.enqueueReadyThread(1303));
    sliceYieldFallbackExecutor.plan(1303, ExitKind::SliceBudgetExhausted);
    sliceYieldFallbackScheduler.failNextReadyThreadAdmissionsForTesting(1);
    const auto failedSliceYieldFallback =
        sliceYieldFallbackScheduler.runNextSlice(25);
    assert(failedSliceYieldFallback.disposition == Disposition::InvariantFailure);
    assert(sliceYieldFallbackScheduler.pendingCount() == 0);
    FakeExecutor::ThreadRecord fallbackRecord{};
    assert(sliceYieldFallbackExecutor.thread(1303, fallbackRecord));
    assert(fallbackRecord.state == FakeExecutor::Session::ThreadState::Ready);
    const auto recoveredSliceYieldFallback =
        sliceYieldFallbackScheduler.runNextSlice(25);
    assert(recoveredSliceYieldFallback.disposition == Disposition::SliceBudgetYield);
    assert(recoveredSliceYieldFallback.threadId == 1303);
    assert(recoveredSliceYieldFallback.requeued);
    assert(sliceYieldFallbackScheduler.contains(1303));

    FakeExecutor svcZeroFallbackExecutor;
    assert(svcZeroFallbackExecutor.initialize());
    assert(svcZeroFallbackExecutor.addThread(1304));
    Scheduler svcZeroFallbackScheduler(svcZeroFallbackExecutor);
    assert(svcZeroFallbackScheduler.enqueueReadyThread(1304));
    svcZeroFallbackExecutor.plan(1304, ExitKind::SupervisorCall, 0);
    svcZeroFallbackScheduler.failNextReadyThreadAdmissionsForTesting(1);
    const auto failedSvcZeroFallback =
        svcZeroFallbackScheduler.runNextSlice(25);
    assert(failedSvcZeroFallback.disposition == Disposition::InvariantFailure);
    assert(svcZeroFallbackScheduler.pendingCount() == 0);
    assert(svcZeroFallbackExecutor.thread(1304, fallbackRecord));
    assert(fallbackRecord.state == FakeExecutor::Session::ThreadState::Ready);
    const auto recoveredSvcZeroFallback =
        svcZeroFallbackScheduler.runNextSlice(25);
    assert(recoveredSvcZeroFallback.disposition == Disposition::SliceBudgetYield);
    assert(recoveredSvcZeroFallback.threadId == 1304);
    assert(recoveredSvcZeroFallback.requeued);
    assert(svcZeroFallbackScheduler.contains(1304));

    return 0;
}
