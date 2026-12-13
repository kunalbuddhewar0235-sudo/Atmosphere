#pragma once

#include "guest_process_session.h"
#include "guest_svc_dispatcher.h"
#include "cooperative_sync_domain.h"
#include "guest_sync_svc_abi.h"

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <type_traits>
#include <utility>
#include <vector>

namespace peanuts::runtime {

namespace detail {
template <typename T, typename = void>
struct HasReadyThreadIds : std::false_type {};
template <typename T>
struct HasReadyThreadIds<T, std::void_t<
    decltype(std::declval<const T&>().readyThreadIds())>> : std::true_type {};
template <typename T, typename = void>
struct HasExitedThreadIds : std::false_type {};
template <typename T>
struct HasExitedThreadIds<T, std::void_t<
    decltype(std::declval<const T&>().exitedThreadIds())>> : std::true_type {};
template <typename T, typename = void>
struct HasReapExitedThread : std::false_type {};
template <typename T>
struct HasReapExitedThread<T, std::void_t<
    decltype(std::declval<T&>().reapExitedThread(uint64_t{}))>> : std::true_type {};
} // namespace detail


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
        ProcessNotReady,
        ProcessStopped,
        ProcessFaulted,
        SliceBudgetYield,
        CooperativeYield,
        KernelServiceBoundary,
        ServiceHandled,
        ServiceRejected,
        ThreadBlocked,
        ThreadExited,
        ThreadReapPending,
        ThreadFaulted,
        BackendRejected,
        InvariantFailure,
    };

    struct StepResult {
        Disposition disposition = Disposition::Idle;
        uint64_t threadId = 0;
        peanuts::cpu::ExitRecord exit{};
        bool requeued = false;
        peanuts::cpu::GuestSvcDisposition serviceDisposition =
            peanuts::cpu::GuestSvcDisposition::Unsupported;
    };

    explicit GuestRoundRobinScheduler(Executor& executor) : executor_(executor) {}

    // Queue admission is tied to both the process and thread lifecycle states.
    // Duplicate entries are rejected rather than silently coalesced.
    bool enqueueReadyThread(uint64_t threadId) {
        if (executor_.state() != GuestProcessSession::State::Ready)
            return false;

        ThreadRecord record{};
        if (!executor_.thread(threadId, record) ||
            record.state != GuestProcessSession::ThreadState::Ready ||
            contains(threadId)) {
            return false;
        }
        if (readyThreadAdmissionFailuresForTesting_ != 0) {
            --readyThreadAdmissionFailuresForTesting_;
            return false;
        }
        try {
            ready_.push_back(threadId);
            return true;
        } catch (...) {
            return false;
        }
    }

    // Runs at most one bounded guest slice. Terminal process states discard
    // all queued work; stale per-thread entries are skipped without execution.
    StepResult runNextSlice(uint64_t guestTickBudget) {
        if (guestTickBudget == 0)
            return {Disposition::InvalidBudget, 0, {}, false};

        const auto processState = executor_.state();
        if (processState == GuestProcessSession::State::Stopped) {
            clear();
            return {Disposition::ProcessStopped, 0, {}, false};
        }
        if (processState == GuestProcessSession::State::Faulted) {
            clear();
            return {Disposition::ProcessFaulted, 0, {}, false};
        }
        if (processState != GuestProcessSession::State::Ready)
            return {Disposition::ProcessNotReady, 0, {}, false};

        // A synchronization handoff may already have transferred ownership
        // before ready-queue admission encountered transient allocation failure.
        // Retry those fixed-capacity wake reservations before selecting a slice.
        retryPendingWakes();
        // Retry individually remembered Ready threads using fixed storage.
        // This also supports executor adapters that do not expose a full
        // readyThreadIds() snapshot.
        retryPendingReadyAdmissions();

        // A previous SVC may have created or resumed Ready threads whose queue
        // admission failed. Re-enumerate session state on later turns so no
        // thread is stranded merely because a host deque allocation failed.
        if (readyReconciliationNeeded_ && admitNewReadyThreads(0))
            readyReconciliationNeeded_ = false;

        // A failed pending-reap queue allocation must not orphan an Exited
        // session record. Production executors expose an authoritative snapshot
        // so the scheduler can reconstruct missing retry entries.
        reconcilePendingReaps();

        // Retry only the pending set observed at the start of this turn.
        // Rotate failed entries so one unavailable TLS release does not starve
        // unrelated runnable guest threads.
        const size_t pendingAttempts = pendingReaps_.size();
        for (size_t i = 0; i < pendingAttempts; ++i) {
            const uint64_t pendingId = pendingReaps_.front();
            if (reapExitedThreadIfAvailable(pendingId)) {
                pendingReaps_.pop_front();
            } else {
                std::rotate(pendingReaps_.begin(), pendingReaps_.begin() + 1,
                            pendingReaps_.end());
            }
        }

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

            const auto stateAfterSlice = executor_.state();
            if (stateAfterSlice == GuestProcessSession::State::Stopped) {
                clear();
                return {Disposition::ProcessStopped, id, exit, false};
            }
            if (stateAfterSlice == GuestProcessSession::State::Faulted) {
                clear();
                return {Disposition::ProcessFaulted, id, exit, false};
            }
            if (stateAfterSlice != GuestProcessSession::State::Ready)
                return {Disposition::InvariantFailure, id, exit, false};

            ThreadRecord after{};
            if (!executor_.thread(id, after))
                return {Disposition::InvariantFailure, id, exit, false};

            switch (after.state) {
            case GuestProcessSession::ThreadState::Faulted:
                clear();
                return {Disposition::ThreadFaulted, id, exit, false};
            case GuestProcessSession::ThreadState::Exited:
                if (!reapExitedThreadIfAvailable(id)) {
                    if (!schedulePendingReap(id))
                        return {Disposition::InvariantFailure, id, exit, false};
                    return {Disposition::ThreadReapPending, id, exit, false};
                }
                return {Disposition::ThreadExited, id, exit, false};
            case GuestProcessSession::ThreadState::Blocked:
                return {Disposition::ThreadBlocked, id, exit, false};
            case GuestProcessSession::ThreadState::Running:
                // runSlice() is synchronous and must return the execution
                // owner to a quiescent state before another thread is selected.
                return {Disposition::InvariantFailure, id, exit, false};
            case GuestProcessSession::ThreadState::Ready:
                break;
            case GuestProcessSession::ThreadState::Initialized:
                return {Disposition::InvariantFailure, id, exit, false};
            }

            if (exit.kind == peanuts::cpu::ExitKind::SliceBudgetExhausted) {
                if (!enqueueReadyThread(id)) {
                    // Preserve the known runnable ID even for executor adapters
                    // without an authoritative ready-thread enumeration hook.
                    (void)rememberPendingReadyAdmission(id);
                    readyReconciliationNeeded_ = true;
                    return {Disposition::InvariantFailure, id, exit, false};
                }
                return {Disposition::SliceBudgetYield, id, exit, true};
            }

            // SVC #0 remains a controlled diagnostic yield only. It is not
            // assigned a Horizon ABI meaning by this scheduler.
            if (exit.kind == peanuts::cpu::ExitKind::SupervisorCall &&
                exit.svcNumber == 0) {
                if (!enqueueReadyThread(id)) {
                    // Preserve the known runnable ID even for executor adapters
                    // without an authoritative ready-thread enumeration hook.
                    (void)rememberPendingReadyAdmission(id);
                    readyReconciliationNeeded_ = true;
                    return {Disposition::InvariantFailure, id, exit, false};
                }
                return {Disposition::CooperativeYield, id, exit, true};
            }

            // Nonzero SVCs are returned to the service boundary. The integrated
            // path below dispatches them and applies state-based requeue rules.
            if (exit.kind == peanuts::cpu::ExitKind::SupervisorCall)
                return {Disposition::KernelServiceBoundary, id, exit, false};

            return {Disposition::BackendRejected, id, exit, false};
        }
        if (!pendingReaps_.empty())
            return {Disposition::ThreadReapPending, pendingReaps_.front(), {}, false};
        return {Disposition::Idle, 0, {}, false};
    }

    // Runs one slice and, for a nonzero SVC, dispatches it only after the
    // executor has returned to a quiescent Ready boundary. A synchronous
    // handled service requeues only if the thread is still Ready. ThreadExit,
    // ProcessExit, Blocked, Unsupported and Invalid outcomes never requeue.
    StepResult runNextSliceWithServices(uint64_t guestTickBudget,
                                        CooperativeSyncDomain* sync = nullptr) {
        resetSyncDomainIfTerminal(sync);
        if (guestTickBudget != 0)
            (void)pumpSyncCompletionsIfAvailable(executor_, 0);
        StepResult step = runNextSlice(guestTickBudget);
        resetSyncDomainIfTerminal(sync);
        // A backend ExplicitStop can signal thread handles from inside
        // runSlice(). Drain those completions at the same scheduler boundary;
        // otherwise a blocked waiter may be the only remaining work and never
        // get another queue-driven scheduling turn.
        const bool threadExitedThisTurn =
            step.disposition == Disposition::ThreadExited ||
            (step.disposition == Disposition::ThreadReapPending &&
             step.exit.kind != peanuts::cpu::ExitKind::None);
        if (threadExitedThisTurn)
            (void)pumpSyncCompletionsIfAvailable(executor_, 0);
        // A pending-reap result with no exit record is a retry from an earlier
        // turn; its synchronization registrations were already retired.
        if (sync && threadExitedThisTurn &&
            !retireThreadFromSyncDomain(*sync, step.threadId)) {
            step.disposition = Disposition::InvariantFailure;
            return step;
        }
        if (step.disposition != Disposition::KernelServiceBoundary)
            return step;

        const auto service = executor_.dispatchSvc(step.threadId, step.exit);
        step.serviceDisposition = service.disposition;
        (void)pumpSyncCompletionsIfAvailable(executor_, 0);
        if (!admitNewReadyThreads(step.threadId)) {
            readyReconciliationNeeded_ = true;
            step.disposition = Disposition::InvariantFailure;
            return step;
        }

        const auto processState = executor_.state();
        if (processState == GuestProcessSession::State::Stopped) {
            clear();
            if (sync) sync->reset();
            step.disposition = Disposition::ProcessStopped;
            return step;
        }
        if (processState == GuestProcessSession::State::Faulted) {
            clear();
            if (sync) sync->reset();
            step.disposition = Disposition::ProcessFaulted;
            return step;
        }
        if (processState != GuestProcessSession::State::Ready) {
            step.disposition = Disposition::InvariantFailure;
            return step;
        }

        ThreadRecord after{};
        if (!executor_.thread(step.threadId, after)) {
            clear();
            step.disposition = Disposition::InvariantFailure;
            return step;
        }

        switch (after.state) {
        case GuestProcessSession::ThreadState::Ready:
            if (service.disposition != peanuts::cpu::GuestSvcDisposition::Handled) {
                // Fail closed: do not resume a thread after an invalid,
                // unsupported, or non-synchronous service result.
                step.disposition = Disposition::ServiceRejected;
                return step;
            }
            if (!enqueueReadyThread(step.threadId)) {
                (void)rememberPendingReadyAdmission(step.threadId);
                readyReconciliationNeeded_ = true;
                step.disposition = Disposition::InvariantFailure;
                return step;
            }
            step.disposition = Disposition::ServiceHandled;
            step.requeued = true;
            return step;
        case GuestProcessSession::ThreadState::Blocked:
            if (service.disposition != peanuts::cpu::GuestSvcDisposition::Blocked) {
                step.disposition = Disposition::ServiceRejected;
                return step;
            }
            step.disposition = Disposition::ThreadBlocked;
            return step;
        case GuestProcessSession::ThreadState::Exited: {
            // Executor termination is committed before sync-domain wake
            // admission. Even when retiring a stale/unavailable waiter fails,
            // TLS cleanup must retain a retry point for this Exited record.
            const bool syncRetired =
                !sync || retireThreadFromSyncDomain(*sync, step.threadId);
            if (!reapExitedThreadIfAvailable(step.threadId)) {
                if (!schedulePendingReap(step.threadId)) {
                    step.disposition = Disposition::InvariantFailure;
                    return step;
                }
                step.disposition = syncRetired
                    ? Disposition::ThreadReapPending
                    : Disposition::InvariantFailure;
                return step;
            }
            step.disposition = syncRetired
                ? Disposition::ThreadExited
                : Disposition::InvariantFailure;
            return step;
        }
        case GuestProcessSession::ThreadState::Faulted:
            clear();
            if (sync) sync->reset();
            step.disposition = Disposition::ThreadFaulted;
            return step;
        case GuestProcessSession::ThreadState::Running:
            step.disposition = Disposition::InvariantFailure;
            return step;
        case GuestProcessSession::ThreadState::Initialized:
            // A thread cannot be returned from an SVC while still dormant.
            step.disposition = Disposition::InvariantFailure;
            return step;
        }
        step.disposition = Disposition::InvariantFailure;
        return step;
    }

    // Wakeup is a scheduler admission transaction. Reserve the queue entry
    // first, then transition Blocked -> Ready. If the executor rejects the
    // transition, remove the reservation. Duplicate wakeups cannot enqueue
    // a thread twice.
    bool wakeBlockedThreadWithContext(
        uint64_t threadId, const peanuts::cpu::A64ThreadState& context) {
        if (executor_.state() != GuestProcessSession::State::Ready ||
            contains(threadId)) return false;
        ThreadRecord before{};
        if (!executor_.thread(threadId, before) ||
            before.state != GuestProcessSession::ThreadState::Blocked) return false;
        try {
            ready_.push_back(threadId);
        } catch (...) {
            return false;
        }
        if (!executor_.resumeThreadWithContext(threadId, context)) {
            ready_.pop_back();
            return false;
        }
        return true;
    }

    // Drain process-owned synchronization completions into saved guest state.
    // The output index is written first; the scheduler then reserves a ready
    // slot and atomically updates the blocked thread's return context/state.
    // A completion is acknowledged only after the wake transaction succeeds.
    template <typename SyncRuntime>
    size_t deliverSyncCompletions(SyncRuntime& runtime) {
        size_t delivered = 0;
        while (const auto completion = runtime.peekCompletion()) {
            ThreadRecord record{};
            if (!executor_.thread(completion->threadId, record)) {
                if (!runtime.acknowledgeCompletion(completion->sequence)) break;
                continue;
            }
            if (record.state == GuestProcessSession::ThreadState::Exited ||
                record.state == GuestProcessSession::ThreadState::Faulted) {
                if (!runtime.acknowledgeCompletion(completion->sequence)) break;
                continue;
            }
            if (record.state == GuestProcessSession::ThreadState::Ready &&
                contains(completion->threadId)) {
                if (!runtime.acknowledgeCompletion(completion->sequence)) break;
                ++delivered;
                continue;
            }
            if (record.state != GuestProcessSession::ThreadState::Blocked)
                break;
            bool outputIndexWritten = false;
            if (!executor_.withAddressSpace([&](peanuts::cpu::GuestAddressSpace& memory) {
                    outputIndexWritten = peanuts::cpu::GuestSyncSvcAbi::writeWaitIndex(
                        memory, completion->outputIndexAddress, completion->index);
                }) || !outputIndexWritten)
                break;
            record.context.x[0] = completion->resultCode;
            if (!wakeBlockedThreadWithContext(completion->threadId, record.context))
                break;
            if (!runtime.acknowledgeCompletion(completion->sequence)) break;
            ++delivered;
        }
        return delivered;
    }

    bool wakeBlockedThread(uint64_t threadId) {
        if (executor_.state() != GuestProcessSession::State::Ready ||
            contains(threadId)) return false;

        ThreadRecord before{};
        if (!executor_.thread(threadId, before) ||
            before.state != GuestProcessSession::ThreadState::Blocked)
            return false;

        // Deterministic failure injection exercises the post-handoff retry path.
        if (readyQueueAdmissionFailuresForTesting_ != 0) {
            --readyQueueAdmissionFailuresForTesting_;
            return false;
        }
        try {
            ready_.push_back(threadId);
        } catch (...) {
            return false;
        }

        if (!executor_.resumeThread(threadId)) {
            ready_.pop_back();
            return false;
        }

        ThreadRecord after{};
        if (!executor_.thread(threadId, after) ||
            after.state != GuestProcessSession::ThreadState::Ready) {
            ready_.pop_back();
            return false;
        }
        return true;
    }

    // A sync-domain handoff has already removed this thread from its waiter
    // structures. Preserve the wake in non-allocating storage if queue admission
    // fails while the executor still correctly reports the thread Blocked.
    bool wakeBlockedThreadOrDefer(uint64_t threadId) {
        if (wakeBlockedThread(threadId)) return true;
        if (executor_.state() != GuestProcessSession::State::Ready ||
            contains(threadId)) return false;
        ThreadRecord record{};
        if (!executor_.thread(threadId, record) ||
            record.state != GuestProcessSession::ThreadState::Blocked)
            return false;
        return addPendingWake(threadId);
    }

    void failNextReadyQueueAdmissionsForTesting(size_t count) {
        readyQueueAdmissionFailuresForTesting_ = count;
    }

    void failNextReadyThreadAdmissionsForTesting(size_t count) {
        readyThreadAdmissionFailuresForTesting_ = count;
    }

    void failNextPendingReapAdmissionsForTesting(size_t count) {
        pendingReapAdmissionFailuresForTesting_ = count;
    }

    bool unlockMutexAndWake(CooperativeSyncDomain& sync,
                             uint64_t mutexId, uint64_t ownerThreadId) {
        return wakeFromSyncDomain(sync, sync.unlockMutex(mutexId, ownerThreadId));
    }

    bool signalConditionAndWake(CooperativeSyncDomain& sync, uint64_t conditionId) {
        return wakeFromSyncDomain(sync, sync.signalCondition(conditionId));
    }

    bool waitConditionAndWake(CooperativeSyncDomain& sync, uint64_t conditionId,
                              uint64_t mutexId, uint64_t threadId) {
        CooperativeSyncDomain::WakeResult wake{};
        if (!sync.waitCondition(conditionId, mutexId, threadId, &wake)) return false;
        return wakeFromSyncDomain(sync, wake);
    }

    bool cancelConditionWaitAndWake(CooperativeSyncDomain& sync, uint64_t conditionId,
                                    uint64_t threadId) {
        CooperativeSyncDomain::WakeResult wake{};
        if (!sync.cancelConditionWait(conditionId, threadId, &wake)) return false;
        return wakeFromSyncDomain(sync, wake);
    }

    // Only a synchronization wake that has completed any required mutex
    // reacquisition may make its guest thread runnable. threadId==0 means
    // "signaled but still queued for mutex reacquisition", not a scheduler wake.
    bool wakeFromSyncDomain(const CooperativeSyncDomain& sync,
                            const CooperativeSyncDomain::WakeResult& wake) {
        if (!wake.ok) return false;
        if (wake.threadId == 0) return true;
        if (sync.isBlocked(wake.threadId)) return false;
        return wakeBlockedThreadOrDefer(wake.threadId);
    }

    // Retire a thread's synchronization registrations and admit any peers
    // receiving direct FIFO mutex ownership handoff.
    bool retireThreadFromSyncDomain(CooperativeSyncDomain& sync, uint64_t threadId) {
        const auto cancellation = sync.terminateThread(threadId);
        if (!cancellation.ok) return false;
        for (const uint64_t awakened : cancellation.awakenedThreads) {
            if (!wakeBlockedThreadOrDefer(awakened)) return false;
        }
        return true;
    }

    bool terminateThreadWithSync(CooperativeSyncDomain& sync, uint64_t threadId) {
        if (executor_.state() != GuestProcessSession::State::Ready) return false;
        ThreadRecord record{};
        if (!executor_.thread(threadId, record) ||
            (record.state != GuestProcessSession::ThreadState::Ready &&
             record.state != GuestProcessSession::ThreadState::Blocked)) return false;
        if (!executor_.terminateThread(threadId)) return false;
        eraseReadyThread(threadId);
        removePendingWake(threadId);
        removePendingReadyAdmission(threadId);

        // Executor termination is already committed. Even if synchronization
        // retirement cannot wake one of the mutex handoff recipients, the
        // exited thread must still be reaped or retained on the retry queue;
        // otherwise a transient TLS-release failure loses its only retry path.
        const bool syncRetired = retireThreadFromSyncDomain(sync, threadId);
        const bool reaped = reapExitedThreadIfAvailable(threadId);
        const bool reapScheduled = reaped || schedulePendingReap(threadId);
        return syncRetired && reapScheduled;
    }

    void resetSyncDomainIfTerminal(CooperativeSyncDomain* sync) {
        if (sync && (executor_.state() == GuestProcessSession::State::Stopped ||
                     executor_.state() == GuestProcessSession::State::Faulted))
            sync->reset();
    }

    void eraseReadyThread(uint64_t threadId) {
        ready_.erase(std::remove(ready_.begin(), ready_.end(), threadId), ready_.end());
    }

    bool contains(uint64_t threadId) const {
        return std::find(ready_.begin(), ready_.end(), threadId) != ready_.end();
    }

    size_t pendingCount() const { return ready_.size(); }
    size_t pendingReapCount() const { return pendingReaps_.size(); }
    size_t pendingWakeCount() const { return pendingWakeCount_; }
    size_t pendingReadyAdmissionCount() const { return pendingReadyAdmissionCount_; }

    void clear() {
        ready_.clear();
        pendingReaps_.clear();
        pendingWakeCount_ = 0;
        pendingWakes_.fill(0);
        pendingReadyAdmissionCount_ = 0;
        pendingReadyAdmissions_.fill(0);
        readyReconciliationNeeded_ = false;
        pendingReapReconciliationNeeded_ = false;
    }

private:
    // Matches GuestProcessExecutor's maximum of 64 live guest processors.
    static constexpr size_t kMaxDeferredWakes = 64;
    static constexpr size_t kMaxPendingReadyAdmissions = 64;

    bool addPendingWake(uint64_t threadId) {
        // Executor termination is also exposed to callers outside this
        // scheduler. Reclaim reservations whose threads have since left the
        // Blocked state before enforcing the fixed-capacity admission limit.
        prunePendingWakeReservations();
        for (size_t i = 0; i < pendingWakeCount_; ++i) {
            if (pendingWakes_[i] == threadId) return true;
        }
        if (pendingWakeCount_ == pendingWakes_.size()) return false;
        pendingWakes_[pendingWakeCount_++] = threadId;
        return true;
    }

    void prunePendingWakeReservations() {
        for (size_t i = 0; i < pendingWakeCount_;) {
            const uint64_t id = pendingWakes_[i];
            ThreadRecord record{};
            if (!executor_.thread(id, record) ||
                record.state != GuestProcessSession::ThreadState::Blocked ||
                contains(id)) {
                removePendingWake(id);
            } else {
                ++i;
            }
        }
    }

    void removeFirstPendingWake() {
        if (pendingWakeCount_ == 0) return;
        for (size_t i = 1; i < pendingWakeCount_; ++i)
            pendingWakes_[i - 1] = pendingWakes_[i];
        pendingWakes_[--pendingWakeCount_] = 0;
    }

    void removePendingWake(uint64_t threadId) {
        if (threadId == 0) return;
        for (size_t i = 0; i < pendingWakeCount_; ++i) {
            if (pendingWakes_[i] != threadId) continue;
            for (size_t j = i + 1; j < pendingWakeCount_; ++j)
                pendingWakes_[j - 1] = pendingWakes_[j];
            pendingWakes_[--pendingWakeCount_] = 0;
            return;
        }
    }

    void rotateFirstPendingWake() {
        if (pendingWakeCount_ < 2) return;
        const uint64_t first = pendingWakes_[0];
        for (size_t i = 1; i < pendingWakeCount_; ++i)
            pendingWakes_[i - 1] = pendingWakes_[i];
        pendingWakes_[pendingWakeCount_ - 1] = first;
    }

    void retryPendingWakes() {
        const size_t attempts = pendingWakeCount_;
        for (size_t i = 0; i < attempts; ++i) {
            if (pendingWakeCount_ == 0) break;
            const uint64_t id = pendingWakes_[0];
            ThreadRecord record{};
            if (!executor_.thread(id, record) ||
                record.state != GuestProcessSession::ThreadState::Blocked ||
                contains(id)) {
                removeFirstPendingWake();
                continue;
            }
            if (wakeBlockedThread(id))
                removeFirstPendingWake();
            else
                rotateFirstPendingWake();
        }
    }

    bool rememberPendingReadyAdmission(uint64_t threadId) {
        if (threadId == 0) return false;
        for (size_t i = 0; i < pendingReadyAdmissionCount_; ++i) {
            if (pendingReadyAdmissions_[i] == threadId) return true;
        }
        if (pendingReadyAdmissionCount_ == pendingReadyAdmissions_.size())
            return false;
        pendingReadyAdmissions_[pendingReadyAdmissionCount_++] = threadId;
        return true;
    }

    void removeFirstPendingReadyAdmission() {
        if (pendingReadyAdmissionCount_ == 0) return;
        for (size_t i = 1; i < pendingReadyAdmissionCount_; ++i)
            pendingReadyAdmissions_[i - 1] = pendingReadyAdmissions_[i];
        pendingReadyAdmissions_[--pendingReadyAdmissionCount_] = 0;
    }

    void removePendingReadyAdmission(uint64_t threadId) {
        if (threadId == 0) return;
        for (size_t i = 0; i < pendingReadyAdmissionCount_; ++i) {
            if (pendingReadyAdmissions_[i] != threadId) continue;
            for (size_t j = i + 1; j < pendingReadyAdmissionCount_; ++j)
                pendingReadyAdmissions_[j - 1] = pendingReadyAdmissions_[j];
            pendingReadyAdmissions_[--pendingReadyAdmissionCount_] = 0;
            return;
        }
    }

    void rotateFirstPendingReadyAdmission() {
        if (pendingReadyAdmissionCount_ < 2) return;
        const uint64_t first = pendingReadyAdmissions_[0];
        for (size_t i = 1; i < pendingReadyAdmissionCount_; ++i)
            pendingReadyAdmissions_[i - 1] = pendingReadyAdmissions_[i];
        pendingReadyAdmissions_[pendingReadyAdmissionCount_ - 1] = first;
    }

    void retryPendingReadyAdmissions() {
        const size_t attempts = pendingReadyAdmissionCount_;
        for (size_t i = 0; i < attempts; ++i) {
            if (pendingReadyAdmissionCount_ == 0) break;
            const uint64_t id = pendingReadyAdmissions_[0];
            ThreadRecord record{};
            if (!executor_.thread(id, record) ||
                record.state != GuestProcessSession::ThreadState::Ready ||
                contains(id)) {
                removeFirstPendingReadyAdmission();
                continue;
            }
            if (enqueueReadyThread(id))
                removeFirstPendingReadyAdmission();
            else
                rotateFirstPendingReadyAdmission();
        }
    }

    bool enqueuePendingReap(uint64_t threadId) {
        if (std::find(pendingReaps_.begin(), pendingReaps_.end(), threadId) !=
            pendingReaps_.end())
            return true;
        if (pendingReapAdmissionFailuresForTesting_ != 0) {
            --pendingReapAdmissionFailuresForTesting_;
            return false;
        }
        try {
            pendingReaps_.push_back(threadId);
            return true;
        } catch (...) {
            return false;
        }
    }

    bool schedulePendingReap(uint64_t threadId) {
        if (enqueuePendingReap(threadId)) return true;
        if constexpr (detail::HasExitedThreadIds<Executor>::value)
            pendingReapReconciliationNeeded_ = true;
        return false;
    }

    void reconcilePendingReaps() {
        if (!pendingReapReconciliationNeeded_) return;
        if constexpr (detail::HasExitedThreadIds<Executor>::value) {
            try {
                const auto exitedIds = executor_.exitedThreadIds();
                bool complete = true;
                for (const uint64_t id : exitedIds) {
                    if (!enqueuePendingReap(id)) {
                        complete = false;
                        break;
                    }
                }
                pendingReapReconciliationNeeded_ = !complete;
            } catch (...) {
                // Keep the retry bit set. The session still owns every Exited
                // record, so a later turn can rebuild the scheduler queue.
            }
        }
    }

    bool reapExitedThreadIfAvailable(uint64_t threadId) {
        if constexpr (detail::HasReapExitedThread<Executor>::value) {
            ThreadRecord record{};
            // A retry may have been completed through another valid owner.
            // Drop an already-removed/non-exited ID rather than retaining a
            // stale queue entry forever.
            if (!executor_.thread(threadId, record) ||
                record.state != GuestProcessSession::ThreadState::Exited)
                return true;
            return executor_.reapExitedThread(threadId);
        }
        return true;
    }

    bool admitNewReadyThreads(uint64_t currentThreadId) {
        if (executor_.state() != GuestProcessSession::State::Ready)
            return true;
        if constexpr (detail::HasReadyThreadIds<Executor>::value) {
            // The scheduler is single-owner, so the original queue length is
            // a stable rollback checkpoint. Avoid a second allocation-tracking
            // vector: recording a successful enqueue must not itself be able
            // to throw and leave that just-enqueued thread outside rollback.
            const size_t originalQueueSize = ready_.size();
            try {
                const auto ids = executor_.readyThreadIds();
                for (const uint64_t id : ids) {
                    if (id == currentThreadId || contains(id)) continue;
                    if (!enqueueReadyThread(id)) {
                        while (ready_.size() > originalQueueSize)
                            ready_.pop_back();
                        return false;
                    }
                }
            } catch (...) {
                // Every admission made by this batch is still at the tail.
                while (ready_.size() > originalQueueSize)
                    ready_.pop_back();
                return false;
            }
        }
        return true;
    }

    struct SyncRuntimeCompletionCallback {
        GuestRoundRobinScheduler* scheduler = nullptr;

        template <typename SyncRuntime>
        size_t operator()(SyncRuntime& runtime) const {
            return scheduler->deliverSyncCompletions(runtime);
        }
    };

    template <typename E>
    auto pumpSyncCompletionsIfAvailable(E& executor, int)
        -> decltype(std::declval<E&>().withSyncRuntime(
            std::declval<SyncRuntimeCompletionCallback>()), static_cast<size_t>(0)) {
        return executor.withSyncRuntime(SyncRuntimeCompletionCallback{this});
    }

    template <typename E>
    size_t pumpSyncCompletionsIfAvailable(E&, long) {
        return 0;
    }

    Executor& executor_;
    std::deque<uint64_t> ready_;
    std::deque<uint64_t> pendingReaps_;
    // The production executor admits at most 64 guest processors. Fixed storage
    // keeps retry bookkeeping available even when host allocation just failed.
    std::array<uint64_t, kMaxDeferredWakes> pendingWakes_{};
    size_t pendingWakeCount_ = 0;
    std::array<uint64_t, kMaxPendingReadyAdmissions> pendingReadyAdmissions_{};
    size_t pendingReadyAdmissionCount_ = 0;
    size_t readyQueueAdmissionFailuresForTesting_ = 0;
    size_t readyThreadAdmissionFailuresForTesting_ = 0;
    size_t pendingReapAdmissionFailuresForTesting_ = 0;
    bool readyReconciliationNeeded_ = false;
    bool pendingReapReconciliationNeeded_ = false;
};

} // namespace peanuts::runtime
