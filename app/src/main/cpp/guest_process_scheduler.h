#pragma once

#include "guest_process_session.h"

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <deque>

namespace peanuts::runtime {

// A deterministic, single-owner FIFO round-robin scheduler for cooperative
// guest slices. This is deliberately not a Horizon KScheduler implementation:
// it has no guest priorities, affinity, preemption, timer interrupts, or
// parallel host execution.
template <typename Executor>
class GuestRoundRobinScheduler {
public:
    using ThreadRecord = typename Executor::ThreadRecord;

    enum class Disposition : uint8_t {
        Idle,
        InvalidBudget,
        SliceBudgetYield,
        CooperativeYield,
        KernelServiceBoundary,
        ThreadBlocked,
        ThreadExited,
        ThreadFaulted,
        BackendRejected,
        InvariantFailure,
    };

    struct StepResult {
        Disposition disposition = Disposition::Idle;
        uint64_t threadId = 0;
        peanuts::cpu::ExitRecord exit{};
        bool requeued = false;
    };

    explicit GuestRoundRobinScheduler(Executor& executor) : executor_(executor) {}

    // Only Ready threads may enter the run queue. Duplicate queue entries are
    // rejected so one thread can never be selected twice from stale bookkeeping.
    bool enqueueReadyThread(uint64_t threadId) {
        ThreadRecord record{};
        if (!executor_.thread(threadId, record) ||
            record.state != GuestProcessSession::ThreadState::Ready ||
            contains(threadId)) {
            return false;
        }
        try {
            ready_.push_back(threadId);
            return true;
        } catch (...) {
            return false;
        }
    }

    // Runs at most one bounded guest slice. A stale entry (thread stopped,
    // blocked, faulted, or removed after a service dispatch) is skipped.
    StepResult runNextSlice(uint64_t guestTickBudget) {
        if (guestTickBudget == 0)
            return {Disposition::InvalidBudget, 0, {}, false};

        const size_t candidates = ready_.size();
        for (size_t i = 0; i < candidates; ++i) {
            const uint64_t id = ready_.front();
            ready_.pop_front();

            ThreadRecord before{};
            if (!executor_.thread(id, before) ||
                before.state != GuestProcessSession::ThreadState::Ready) {
                continue;
            }

            const auto exit = executor_.runSlice(id, guestTickBudget);
            ThreadRecord after{};
            if (!executor_.thread(id, after))
                return {Disposition::InvariantFailure, id, exit, false};

            switch (after.state) {
            case GuestProcessSession::ThreadState::Faulted:
                return {Disposition::ThreadFaulted, id, exit, false};
            case GuestProcessSession::ThreadState::Exited:
                return {Disposition::ThreadExited, id, exit, false};
            case GuestProcessSession::ThreadState::Blocked:
                return {Disposition::ThreadBlocked, id, exit, false};
            case GuestProcessSession::ThreadState::Running:
                // runSlice() is synchronous and must return the execution
                // owner to a quiescent state before the scheduler selects again.
                return {Disposition::InvariantFailure, id, exit, false};
            case GuestProcessSession::ThreadState::Ready:
                break;
            }

            if (exit.kind == peanuts::cpu::ExitKind::SliceBudgetExhausted) {
                if (!enqueueReadyThread(id))
                    return {Disposition::InvariantFailure, id, exit, false};
                return {Disposition::SliceBudgetYield, id, exit, true};
            }

            // SVC #0 is the existing controlled-fixture cooperative yield
            // boundary only. It is not assigned a Horizon ABI meaning here.
            if (exit.kind == peanuts::cpu::ExitKind::SupervisorCall &&
                exit.svcNumber == 0) {
                if (!enqueueReadyThread(id))
                    return {Disposition::InvariantFailure, id, exit, false};
                return {Disposition::CooperativeYield, id, exit, true};
            }

            // All other SVCs are handed back to the kernel/service boundary.
            // The caller must dispatch verified semantics and explicitly
            // enqueue the thread again only if that service leaves it Ready.
            if (exit.kind == peanuts::cpu::ExitKind::SupervisorCall)
                return {Disposition::KernelServiceBoundary, id, exit, false};

            return {Disposition::BackendRejected, id, exit, false};
        }
        return {Disposition::Idle, 0, {}, false};
    }

    bool contains(uint64_t threadId) const {
        return std::find(ready_.begin(), ready_.end(), threadId) != ready_.end();
    }

    size_t pendingCount() const { return ready_.size(); }

    void clear() { ready_.clear(); }

private:
    Executor& executor_;
    std::deque<uint64_t> ready_;
};

} // namespace peanuts::runtime
