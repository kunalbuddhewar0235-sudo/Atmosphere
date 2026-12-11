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
        if (rejectNextResume_) {
            rejectNextResume_ = false;
            return false;
        }
        return session_.resumeThread(id);
    }
    void rejectNextResumeForTest() { rejectNextResume_ = true; }

private:
    Session session_;
    std::unordered_map<uint64_t, std::deque<peanuts::cpu::ExitRecord>> plans_;
    std::vector<uint64_t> executionOrder_;
    bool rejectNextResume_ = false;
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

    return 0;
}
