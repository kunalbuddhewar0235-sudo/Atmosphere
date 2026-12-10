#include "guest_process_scheduler.h"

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

    bool thread(uint64_t id, ThreadRecord& out) const {
        return session_.thread(id, out);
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

private:
    Session session_;
    std::unordered_map<uint64_t, std::deque<peanuts::cpu::ExitRecord>> plans_;
    std::vector<uint64_t> executionOrder_;
};

int main() {
    using Scheduler = peanuts::runtime::GuestRoundRobinScheduler<FakeExecutor>;
    using Disposition = Scheduler::Disposition;
    using ExitKind = peanuts::cpu::ExitKind;

    FakeExecutor executor;
    assert(executor.initialize());
    assert(executor.addThread(1));
    assert(executor.addThread(2));
    assert(executor.addThread(3));
    executor.plan(1, ExitKind::SliceBudgetExhausted);  // first turn rotates to tail
    executor.plan(2, ExitKind::SupervisorCall, 0);      // controlled yield
    executor.plan(1, ExitKind::SupervisorCall, 0x0A);   // next turn reaches service boundary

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

    // FIFO order is retained while each cooperative yield rotates to the tail.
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

    // A nonzero SVC is returned to the service boundary and is not silently
    // requeued. A verified service caller must explicitly make it runnable.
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
    assert(scheduler.contains(2)); // stale entry remains behind thread 1
    step = scheduler.runNextSlice(50);
    assert(step.disposition == Disposition::SliceBudgetYield && step.threadId == 1);
    assert(!scheduler.contains(2) && scheduler.pendingCount() == 1);

    // Terminal faults are surfaced and never put back on the ready queue.
    FakeExecutor faultExecutor;
    assert(faultExecutor.initialize() && faultExecutor.addThread(9));
    faultExecutor.plan(9, ExitKind::MemoryFault);
    Scheduler faultScheduler(faultExecutor);
    assert(faultScheduler.enqueueReadyThread(9));
    step = faultScheduler.runNextSlice(10);
    assert(step.disposition == Disposition::ThreadFaulted);
    assert(step.threadId == 9 && !step.requeued);
    assert(faultScheduler.pendingCount() == 0);
    FakeExecutor::ThreadRecord faulted{};
    assert(faultExecutor.thread(9, faulted));
    assert(faulted.state == FakeExecutor::Session::ThreadState::Faulted);
    assert(faulted.lastExit.kind == ExitKind::MemoryFault);

    // An exited entry already in the queue is skipped rather than executed.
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
