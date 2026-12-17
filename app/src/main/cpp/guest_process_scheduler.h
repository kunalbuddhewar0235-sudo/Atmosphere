#pragma once

#include "guest_process_session.h"
#include "guest_svc_dispatcher.h"
#include "cooperative_sync_domain.h"
#include "guest_sync_svc_abi.h"

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <type_traits>
#include <unordered_map>
#include <unordered_set>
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
struct HasReapExitedThread : std::false_type {};
template <typename T>
struct HasReapExitedThread<T, std::void_t<
    decltype(std::declval<T&>().reapExitedThread(uint64_t{}))>> : std::true_type {};
template <typename T, typename = void>
struct HasLifecycleGeneration : std::false_type {};
template <typename T>
struct HasLifecycleGeneration<T, std::void_t<
    decltype(std::declval<const T&>().lifecycleGeneration())>> : std::true_type {};
template <typename T, typename = void>
struct HasCooperativeYieldAuthorization : std::false_type {};
template <typename T>
struct HasCooperativeYieldAuthorization<T, std::void_t<
    decltype(std::declval<T&>().authorizeCooperativeYieldResume(
        uint64_t{}, std::declval<const peanuts::cpu::ExitRecord&>()))>>
    : std::true_type {};
} // namespace detail


// A deterministic, single-owner FIFO round-robin scheduler for cooperative
// guest slices. This is deliberately not a Horizon KScheduler implementation:
// it has no guest priorities, affinity, preemption, timer interrupts, or
// parallel host execution.
template <typename Executor>
class GuestRoundRobinScheduler {
private:
    struct QueueEntry {
        uint64_t threadId = 0;
        uint64_t ticket = 0;
    };

public:
    using ThreadRecord = typename Executor::ThreadRecord;

    // Bound scheduler maintenance work before each guest execution slice.
    static constexpr size_t kMaxPendingReapRetriesPerTurn = 8;
    static constexpr size_t kMaxPendingSyncWakeRetriesPerTurn = 8;
    static constexpr size_t kMaxReadyQueueEntriesVisitedPerTurn = 16;
    static constexpr size_t kMaxStaleSyncWakeEntriesPerTurn = 16;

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
        ThreadWakePending,
        ThreadFaulted,
        BackendRejected,
        InvariantFailure,
        QueueMaintenancePending,
    };

    struct StepResult {
        Disposition disposition = Disposition::Idle;
        uint64_t threadId = 0;
        peanuts::cpu::ExitRecord exit{};
        bool requeued = false;
        peanuts::cpu::GuestSvcDisposition serviceDisposition =
            peanuts::cpu::GuestSvcDisposition::Unsupported;
    };

    struct QueueInvariantReport {
        bool readyQueueConsistent = true;
        bool pendingSyncWakeQueueConsistent = true;
        bool pendingReapQueueConsistent = true;

        bool ok() const {
            return readyQueueConsistent &&
                   pendingSyncWakeQueueConsistent &&
                   pendingReapQueueConsistent;
        }
    };

    explicit GuestRoundRobinScheduler(Executor& executor)
        : executor_(executor),
          observedLifecycleGeneration_(readExecutorLifecycleGeneration(executor)) {}

    // Queue admission is tied to both the process and thread lifecycle states.
    // Duplicate entries are rejected rather than silently coalesced.
    bool enqueueReadyThread(uint64_t threadId) {
        (void)synchronizeLifecycleGeneration();
        if (executor_.state() != GuestProcessSession::State::Ready)
            return false;

        ThreadRecord record{};
        if (!executor_.thread(threadId, record) ||
            record.state != GuestProcessSession::ThreadState::Ready)
            return false;
        return enqueueReadyEntry(threadId);
    }

    // Runs at most one bounded guest slice. Terminal process states discard
    // all queued work; stale per-thread entries are skipped without execution.
    StepResult runNextSlice(uint64_t guestTickBudget, bool retrySyncWakes = true) {
        (void)synchronizeLifecycleGeneration();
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
        if (processState != GuestProcessSession::State::Ready) {
            if (processState == GuestProcessSession::State::Empty ||
                processState == GuestProcessSession::State::Created ||
                processState == GuestProcessSession::State::Loading)
                clear();
            return {Disposition::ProcessNotReady, 0, {}, false};
        }

        // Retry synchronization wakeups that already transferred kernel-model
        // ownership but could not yet complete the guest Blocked -> Ready transition.
        // Only inspect the set present at turn start, and rotate failures so they
        // cannot monopolize a scheduler turn.
        if (retrySyncWakes) retryPendingSyncWakes();

        // Retry only the pending set observed at the start of this turn.
        // Rotate failed entries so one unavailable TLS release does not starve
        // unrelated runnable guest threads.
        const size_t pendingAttempts =
            std::min(pendingReaps_.size(), kMaxPendingReapRetriesPerTurn);
        for (size_t i = 0; i < pendingAttempts; ++i) {
            const uint64_t pendingId = pendingReaps_.front();
            if (reapExitedThreadIfAvailable(pendingId)) {
                pendingReaps_.pop_front();
                pendingReapIds_.erase(pendingId);
            } else if (!rotatePendingReapFront()) {
                // Keep this item at the head when queue growth cannot allocate.
                break;
            }
        }

        const size_t candidates = readyThreadTickets_.size();
        size_t processedCandidates = 0;
        size_t readyEntriesVisited = 0;
        while (!ready_.empty()) {
            if (candidates != 0 && processedCandidates >= candidates)
                break;
            if (readyEntriesVisited >= kMaxReadyQueueEntriesVisitedPerTurn)
                return {Disposition::QueueMaintenancePending, 0, {}, false};

            const QueueEntry entry = ready_.front();
            ready_.pop_front();
            ++readyEntriesVisited;
            const auto active = readyThreadTickets_.find(entry.threadId);
            if (active == readyThreadTickets_.end() ||
                active->second != entry.ticket)
                continue;
            readyThreadTickets_.erase(active);
            ++processedCandidates;
            const uint64_t id = entry.threadId;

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
                    if (!enqueuePendingReap(id))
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
                if (!enqueueReadyThread(id))
                    return {Disposition::InvariantFailure, id, exit, false};
                return {Disposition::SliceBudgetYield, id, exit, true};
            }

            // SVC #0 remains a controlled diagnostic yield only. It is not
            // assigned a Horizon ABI meaning by this scheduler.
            if (exit.kind == peanuts::cpu::ExitKind::SupervisorCall &&
                exit.svcNumber == 0) {
                // SVC #0 is interpreted as a scheduler yield, not dispatched
                // as a Horizon service. Executors with a replay guard must
                // explicitly authorize this exact boundary before requeue.
                if constexpr (detail::HasCooperativeYieldAuthorization<Executor>::value) {
                    if (!executor_.authorizeCooperativeYieldResume(id, exit))
                        return {Disposition::InvariantFailure, id, exit, false};
                }
                if (!enqueueReadyThread(id))
                    return {Disposition::InvariantFailure, id, exit, false};
                return {Disposition::CooperativeYield, id, exit, true};
            }

            // Nonzero SVCs are returned to the service boundary. The integrated
            // path below dispatches them and applies state-based requeue rules.
            if (exit.kind == peanuts::cpu::ExitKind::SupervisorCall)
                return {Disposition::KernelServiceBoundary, id, exit, false};

            return {Disposition::BackendRejected, id, exit, false};
        }
        if (!ready_.empty())
            return {Disposition::QueueMaintenancePending, 0, {}, false};
        if (!pendingReaps_.empty())
            return {Disposition::ThreadReapPending, pendingReaps_.front(), {}, false};
        if (!pendingSyncWakes_.empty()) {
            const QueueEntry& entry = pendingSyncWakes_.front();
            const auto active = pendingSyncWakeTickets_.find(entry.threadId);
            if (active != pendingSyncWakeTickets_.end() &&
                active->second == entry.ticket)
                return {Disposition::ThreadWakePending, entry.threadId, {}, false};
            return {Disposition::QueueMaintenancePending, 0, {}, false};
        }
        if (!pendingSyncWakeTickets_.empty())
            return {Disposition::ThreadWakePending, 0, {}, false};
        return {Disposition::Idle, 0, {}, false};
    }

    // Runs one slice and, for a nonzero SVC, dispatches it only after the
    // executor has returned to a quiescent Ready boundary. A synchronous
    // handled service requeues only if the thread is still Ready. ThreadExit,
    // ProcessExit, Blocked, Unsupported and Invalid outcomes never requeue.
    StepResult runNextSliceWithServices(uint64_t guestTickBudget,
                                        CooperativeSyncDomain* sync = nullptr) {
        (void)synchronizeLifecycleGeneration();
        resetSyncDomainIfLifecyclePending(sync);
        resetSyncDomainIfTerminal(sync);
        if (guestTickBudget != 0)
            (void)pumpSyncCompletionsIfAvailable(executor_, 0);

        // Retry pending handoffs before reserving termination notifications.
        // runNextSlice's wake retry is suppressed below so the selected ready
        // thread cannot change after its reservation is prepared.
        if (sync) retryPendingSyncWakes();
        CooperativeSyncDomain::CancellationResult cancellation{};
        uint64_t preparedThreadId = 0;
        if (sync && guestTickBudget != 0 &&
            !prepareNextRunnableThreadRetirement(*sync, preparedThreadId, cancellation)) {
            return {Disposition::QueueMaintenancePending, 0, {}, false};
        }

        StepResult step = runNextSlice(guestTickBudget, sync == nullptr);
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
            (step.threadId != preparedThreadId ||
             !retireThreadFromSyncDomain(*sync, step.threadId, cancellation))) {
            step.disposition = Disposition::InvariantFailure;
            return step;
        }
        if (step.disposition != Disposition::KernelServiceBoundary)
            return step;

        const auto service = executor_.dispatchSvc(step.threadId, step.exit);
        step.serviceDisposition = service.disposition;
        (void)pumpSyncCompletionsIfAvailable(executor_, 0);
        if (!admitNewReadyThreads(step.threadId)) {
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
        case GuestProcessSession::ThreadState::Exited:
            if (sync &&
                (step.threadId != preparedThreadId ||
                 !retireThreadFromSyncDomain(*sync, step.threadId, cancellation))) {
                step.disposition = Disposition::InvariantFailure;
                return step;
            }
            if (!reapExitedThreadIfAvailable(step.threadId)) {
                if (!enqueuePendingReap(step.threadId)) {
                    step.disposition = Disposition::InvariantFailure;
                    return step;
                }
                step.disposition = Disposition::ThreadReapPending;
                return step;
            }
            step.disposition = Disposition::ThreadExited;
            return step;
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
        (void)synchronizeLifecycleGeneration();
        if (executor_.state() != GuestProcessSession::State::Ready ||
            contains(threadId)) return false;
        ThreadRecord before{};
        if (!executor_.thread(threadId, before) ||
            before.state != GuestProcessSession::ThreadState::Blocked) return false;
        if (!enqueueReadyEntry(threadId)) return false;
        if (!executor_.resumeThreadWithContext(threadId, context)) {
            rollbackReadyAdmission(threadId);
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
        (void)synchronizeLifecycleGeneration();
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
        (void)synchronizeLifecycleGeneration();
        if (executor_.state() != GuestProcessSession::State::Ready ||
            contains(threadId)) return false;

        ThreadRecord before{};
        if (!executor_.thread(threadId, before) ||
            before.state != GuestProcessSession::ThreadState::Blocked)
            return false;

        if (!enqueueReadyEntry(threadId)) return false;

        if (!executor_.resumeThread(threadId)) {
            rollbackReadyAdmission(threadId);
            return false;
        }

        ThreadRecord after{};
        if (!executor_.thread(threadId, after) ||
            after.state != GuestProcessSession::ThreadState::Ready) {
            rollbackReadyAdmission(threadId);
            return false;
        }
        return true;
    }

    bool unlockMutexAndWake(CooperativeSyncDomain& sync,
                             uint64_t mutexId, uint64_t ownerThreadId) {
        (void)synchronizeLifecycleGeneration();
        resetSyncDomainIfLifecyclePending(&sync);
        return wakeFromSyncDomain(sync, sync.unlockMutex(mutexId, ownerThreadId));
    }

    bool signalConditionAndWake(CooperativeSyncDomain& sync, uint64_t conditionId) {
        (void)synchronizeLifecycleGeneration();
        resetSyncDomainIfLifecyclePending(&sync);
        return wakeFromSyncDomain(sync, sync.signalCondition(conditionId));
    }

    bool waitConditionAndWake(CooperativeSyncDomain& sync, uint64_t conditionId,
                              uint64_t mutexId, uint64_t threadId) {
        (void)synchronizeLifecycleGeneration();
        resetSyncDomainIfLifecyclePending(&sync);
        CooperativeSyncDomain::WakeResult wake{};
        if (!sync.waitCondition(conditionId, mutexId, threadId, &wake)) return false;
        return wakeFromSyncDomain(sync, wake);
    }

    bool cancelConditionWaitAndWake(CooperativeSyncDomain& sync, uint64_t conditionId,
                                    uint64_t threadId) {
        (void)synchronizeLifecycleGeneration();
        resetSyncDomainIfLifecyclePending(&sync);
        CooperativeSyncDomain::WakeResult wake{};
        if (!sync.cancelConditionWait(conditionId, threadId, &wake)) return false;
        return wakeFromSyncDomain(sync, wake);
    }

    // Only a synchronization wake that has completed any required mutex
    // reacquisition may make its guest thread runnable. threadId==0 means
    // "signaled but still queued for mutex reacquisition", not a scheduler wake.
    bool wakeFromSyncDomain(const CooperativeSyncDomain& sync,
                            const CooperativeSyncDomain::WakeResult& wake) {
        // A delayed wake result belongs to the lifecycle that produced it.
        // Reject it if this call discovers a new epoch or a prior non-sync-aware
        // call has not yet handed the old sync domain back for reset.
        if (synchronizeLifecycleGeneration() || syncDomainResetPending_)
            return false;
        if (!wake.ok) return false;
        if (wake.threadId == 0) return true;
        if (sync.isBlocked(wake.threadId)) return false;
        // The sync domain may already have handed ownership to this thread.
        // Retain a failed scheduler admission for bounded retry rather than
        // losing the only wake notification.
        return wakeBlockedThreadOrDefer(wake.threadId);
    }

    // Retire a thread's synchronization registrations and admit any peers
    // receiving direct FIFO mutex ownership handoff.
    bool prepareNextRunnableThreadRetirement(
        CooperativeSyncDomain& sync, uint64_t& preparedThreadId,
        CooperativeSyncDomain::CancellationResult& cancellation) {
        preparedThreadId = 0;
        cancellation.ok = false;
        cancellation.awakenedThreads.clear();

        // Mirror runNextSlice's first-valid-ticket selection without popping
        // entries or mutating scheduler membership.
        for (const QueueEntry& entry : ready_) {
            const auto active = readyThreadTickets_.find(entry.threadId);
            if (active == readyThreadTickets_.end() ||
                active->second != entry.ticket)
                continue;

            ThreadRecord record{};
            if (!executor_.thread(entry.threadId, record) ||
                record.state != GuestProcessSession::ThreadState::Ready)
                continue;

            preparedThreadId = entry.threadId;
            if (sync.prepareThreadTermination(preparedThreadId, cancellation))
                return true;
            preparedThreadId = 0;
            return false;
        }
        return true;
    }

    bool retireThreadFromSyncDomain(
        CooperativeSyncDomain& sync, uint64_t threadId,
        CooperativeSyncDomain::CancellationResult& cancellation) {
        if (!sync.terminateThread(threadId, cancellation)) return false;
        erasePendingSyncWake(threadId);
        for (const uint64_t awakened : cancellation.awakenedThreads) {
            if (!wakeBlockedThreadOrDefer(awakened)) return false;
        }
        return true;
    }

    bool terminateThreadWithSync(CooperativeSyncDomain& sync, uint64_t threadId) {
        (void)synchronizeLifecycleGeneration();
        resetSyncDomainIfLifecyclePending(&sync);
        if (executor_.state() != GuestProcessSession::State::Ready) return false;
        ThreadRecord record{};
        if (!executor_.thread(threadId, record) ||
            (record.state != GuestProcessSession::ThreadState::Ready &&
             record.state != GuestProcessSession::ThreadState::Blocked)) return false;

        // Allocate every possible handoff notification before the executor
        // marks the thread Exited. If reserve fails, both executor and sync
        // state remain untouched and the caller can retry.
        CooperativeSyncDomain::CancellationResult cancellation{};
        if (!sync.prepareThreadTermination(threadId, cancellation)) return false;
        if (!executor_.terminateThread(threadId)) return false;
        eraseReadyThread(threadId);
        if (!retireThreadFromSyncDomain(sync, threadId, cancellation)) return false;
        if (reapExitedThreadIfAvailable(threadId)) return true;
        return enqueuePendingReap(threadId);
    }

    void resetSyncDomainIfLifecyclePending(CooperativeSyncDomain* sync) {
        if (sync && syncDomainResetPending_) {
            sync->reset();
            syncDomainResetPending_ = false;
        }
    }

    void resetSyncDomainIfTerminal(CooperativeSyncDomain* sync) {
        if (sync && (executor_.state() == GuestProcessSession::State::Stopped ||
                     executor_.state() == GuestProcessSession::State::Faulted)) {
            sync->reset();
            syncDomainResetPending_ = false;
        }
    }

    // Invalidate an existing ticket in O(1). Its FIFO tombstone is discarded
    // incrementally by the bounded scheduler scan.
    void eraseReadyThread(uint64_t threadId) {
        (void)synchronizeLifecycleGeneration();
        readyThreadTickets_.erase(threadId);
    }

    bool contains(uint64_t threadId) const {
        return readyThreadTickets_.find(threadId) != readyThreadTickets_.end();
    }

    size_t pendingCount() const { return readyThreadTickets_.size(); }
    size_t pendingReapCount() const { return pendingReaps_.size(); }
    size_t pendingSyncWakeCount() const { return pendingSyncWakeTickets_.size(); }
    size_t readyQueueEntryCountForTesting() const { return ready_.size(); }
    size_t pendingSyncWakeQueueEntryCountForTesting() const {
        return pendingSyncWakes_.size();
    }

    // O(N) structural audit intended only for tests and diagnostics. Stale
    // queue entries are legal tombstones; every active membership ticket must,
    // however, have exactly one matching FIFO entry. Reap deque/set membership
    // must remain an exact bijection.
    QueueInvariantReport queueInvariantReportForTesting() const {
        QueueInvariantReport report{};

        try {
            std::unordered_map<uint64_t, size_t> activeReadyMatches;
            activeReadyMatches.reserve(readyThreadTickets_.size());
            for (const QueueEntry& entry : ready_) {
                const auto active = readyThreadTickets_.find(entry.threadId);
                if (active != readyThreadTickets_.end() &&
                    active->second == entry.ticket)
                    ++activeReadyMatches[entry.threadId];
            }
            if (activeReadyMatches.size() != readyThreadTickets_.size()) {
                report.readyQueueConsistent = false;
            } else {
                for (const auto& active : readyThreadTickets_) {
                    const auto matches = activeReadyMatches.find(active.first);
                    if (active.first == 0 || active.second == 0 ||
                        matches == activeReadyMatches.end() ||
                        matches->second != 1) {
                        report.readyQueueConsistent = false;
                        break;
                    }
                }
            }
        } catch (...) {
            report.readyQueueConsistent = false;
        }

        try {
            std::unordered_map<uint64_t, size_t> activeWakeMatches;
            activeWakeMatches.reserve(pendingSyncWakeTickets_.size());
            for (const QueueEntry& entry : pendingSyncWakes_) {
                const auto active = pendingSyncWakeTickets_.find(entry.threadId);
                if (active != pendingSyncWakeTickets_.end() &&
                    active->second == entry.ticket)
                    ++activeWakeMatches[entry.threadId];
            }
            if (activeWakeMatches.size() != pendingSyncWakeTickets_.size()) {
                report.pendingSyncWakeQueueConsistent = false;
            } else {
                for (const auto& active : pendingSyncWakeTickets_) {
                    const auto matches = activeWakeMatches.find(active.first);
                    if (active.first == 0 || active.second == 0 ||
                        matches == activeWakeMatches.end() ||
                        matches->second != 1) {
                        report.pendingSyncWakeQueueConsistent = false;
                        break;
                    }
                }
            }
        } catch (...) {
            report.pendingSyncWakeQueueConsistent = false;
        }

        try {
            std::unordered_set<uint64_t> queuedReaps;
            queuedReaps.reserve(pendingReaps_.size());
            for (const uint64_t threadId : pendingReaps_) {
                if (threadId == 0 || !queuedReaps.insert(threadId).second) {
                    report.pendingReapQueueConsistent = false;
                    break;
                }
            }
            if (queuedReaps.size() != pendingReapIds_.size()) {
                report.pendingReapQueueConsistent = false;
            } else {
                for (const uint64_t threadId : pendingReapIds_) {
                    if (queuedReaps.find(threadId) == queuedReaps.end()) {
                        report.pendingReapQueueConsistent = false;
                        break;
                    }
                }
            }
        } catch (...) {
            report.pendingReapQueueConsistent = false;
        }

        return report;
    }

    void clear() {
        ready_.clear();
        readyThreadTickets_.clear();
        pendingReaps_.clear();
        pendingReapIds_.clear();
        pendingSyncWakes_.clear();
        pendingSyncWakeTickets_.clear();
    }

private:
    static uint64_t readExecutorLifecycleGeneration(const Executor& executor) {
        if constexpr (detail::HasLifecycleGeneration<Executor>::value)
            return executor.lifecycleGeneration();
        return 0;
    }

    // Clearing on a new lifecycle epoch prevents numeric thread IDs from
    // inheriting ready, wake, or reap work from the previous process.
    bool synchronizeLifecycleGeneration() {
        if constexpr (detail::HasLifecycleGeneration<Executor>::value) {
            const uint64_t current = readExecutorLifecycleGeneration(executor_);
            if (current != observedLifecycleGeneration_) {
                clear();
                observedLifecycleGeneration_ = current;
                syncDomainResetPending_ = true;
                return true;
            }
        }
        return false;
    }

    // Roll back a just-appended admission after a failed wake transaction.
    // Since this admission is the single scheduler owner's most recent queue
    // mutation, removing the matching tail avoids manufacturing a tombstone.
    // If another mutation intervened, invalidate the ticket and let bounded
    // stale-entry cleanup retire it safely.
    void rollbackReadyAdmission(uint64_t threadId) {
        const auto active = readyThreadTickets_.find(threadId);
        if (active == readyThreadTickets_.end()) return;
        const uint64_t ticket = active->second;
        if (!ready_.empty() && ready_.back().threadId == threadId &&
            ready_.back().ticket == ticket)
            ready_.pop_back();
        readyThreadTickets_.erase(active);
    }

    uint64_t allocateQueueTicket() {
        ++nextQueueTicket_;
        if (nextQueueTicket_ == 0) ++nextQueueTicket_;
        return nextQueueTicket_;
    }

    bool enqueueReadyEntry(uint64_t threadId) {
        const uint64_t ticket = allocateQueueTicket();
        bool registered = false;
        try {
            const auto inserted = readyThreadTickets_.emplace(threadId, ticket);
            if (!inserted.second) return false;
            registered = true;
            ready_.push_back({threadId, ticket});
            return true;
        } catch (...) {
            if (registered) readyThreadTickets_.erase(threadId);
            return false;
        }
    }

    void erasePendingSyncWake(uint64_t threadId) {
        pendingSyncWakeTickets_.erase(threadId);
    }

    bool rotatePendingSyncWakeFront() {
        if (pendingSyncWakes_.empty()) return true;
        try {
            pendingSyncWakes_.push_back(pendingSyncWakes_.front());
        } catch (...) {
            return false;
        }
        pendingSyncWakes_.pop_front();
        return true;
    }

    bool enqueuePendingSyncWake(uint64_t threadId) {
        if (threadId == 0) return false;
        const uint64_t ticket = allocateQueueTicket();
        bool registered = false;
        try {
            const auto inserted = pendingSyncWakeTickets_.emplace(threadId, ticket);
            if (!inserted.second) return true;
            registered = true;
            pendingSyncWakes_.push_back({threadId, ticket});
            return true;
        } catch (...) {
            if (registered) pendingSyncWakeTickets_.erase(threadId);
            return false;
        }
    }

    // A sync-domain handoff is committed before the executor is resumed. If
    // that resume is temporarily unavailable, remember the thread ID and retry
    // from a later scheduler turn. The queue is deduplicated and bounded by the
    // failed entries are rotated for fairness.
    bool wakeBlockedThreadOrDefer(uint64_t threadId) {
        if (threadId == 0) return false;
        if (contains(threadId)) return true;

        ThreadRecord before{};
        if (!executor_.thread(threadId, before)) return false;
        if (before.state == GuestProcessSession::ThreadState::Ready) {
            if (enqueueReadyThread(threadId)) return true;
            return enqueuePendingSyncWake(threadId);
        }
        if (before.state != GuestProcessSession::ThreadState::Blocked) return false;
        if (wakeBlockedThread(threadId)) return true;

        ThreadRecord after{};
        if (!executor_.thread(threadId, after)) return false;
        if (after.state == GuestProcessSession::ThreadState::Ready)
            return contains(threadId) || enqueueReadyThread(threadId) ||
                   enqueuePendingSyncWake(threadId);
        if (after.state == GuestProcessSession::ThreadState::Blocked)
            return enqueuePendingSyncWake(threadId);
        return false;
    }

    void retryPendingSyncWakes() {
        const size_t attempts = std::min(
            pendingSyncWakeTickets_.size(), kMaxPendingSyncWakeRetriesPerTurn);
        size_t processedAttempts = 0;
        size_t staleEntriesVisited = 0;
        while (!pendingSyncWakes_.empty()) {
            QueueEntry entry{};
            bool foundActive = false;
            while (!pendingSyncWakes_.empty()) {
                entry = pendingSyncWakes_.front();
                const auto active = pendingSyncWakeTickets_.find(entry.threadId);
                if (active != pendingSyncWakeTickets_.end() &&
                    active->second == entry.ticket) {
                    foundActive = true;
                    break;
                }
                pendingSyncWakes_.pop_front();
                ++staleEntriesVisited;
                if (staleEntriesVisited >= kMaxStaleSyncWakeEntriesPerTurn)
                    break;
            }
            if (!foundActive ||
                staleEntriesVisited >= kMaxStaleSyncWakeEntriesPerTurn ||
                processedAttempts >= attempts)
                break;
            ++processedAttempts;

            const uint64_t threadId = entry.threadId;
            ThreadRecord record{};
            bool completed = false;
            if (!executor_.thread(threadId, record) ||
                record.state == GuestProcessSession::ThreadState::Exited ||
                record.state == GuestProcessSession::ThreadState::Faulted ||
                record.state == GuestProcessSession::ThreadState::Initialized) {
                completed = true;
            } else if (record.state == GuestProcessSession::ThreadState::Ready) {
                completed = contains(threadId) || enqueueReadyThread(threadId);
            } else if (record.state == GuestProcessSession::ThreadState::Blocked) {
                completed = wakeBlockedThread(threadId);
                if (!completed && executor_.thread(threadId, record) &&
                    record.state == GuestProcessSession::ThreadState::Ready)
                    completed = contains(threadId) || enqueueReadyThread(threadId);
            }

            if (completed) {
                pendingSyncWakes_.pop_front();
                pendingSyncWakeTickets_.erase(threadId);
            } else {
                const auto active = pendingSyncWakeTickets_.find(threadId);
                if (active == pendingSyncWakeTickets_.end() ||
                    active->second != entry.ticket) {
                    pendingSyncWakes_.pop_front();
                    continue;
                }
                if (!rotatePendingSyncWakeFront()) break;
            }
        }
    }

    bool rotatePendingReapFront() {
        if (pendingReaps_.empty()) return true;
        try {
            pendingReaps_.push_back(pendingReaps_.front());
        } catch (...) {
            return false;
        }
        pendingReaps_.pop_front();
        return true;
    }

    bool enqueuePendingReap(uint64_t threadId) {
        try {
            if (!pendingReapIds_.insert(threadId).second) return true;
            pendingReaps_.push_back(threadId);
            return true;
        } catch (...) {
            pendingReapIds_.erase(threadId);
            return false;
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
            std::vector<uint64_t> added;
            try {
                const auto ids = executor_.readyThreadIds();
                added.reserve(ids.size());
                for (const uint64_t id : ids) {
                    if (id == currentThreadId || contains(id)) continue;
                    if (!enqueueReadyThread(id)) {
                        for (size_t i = added.size(); i > 0; --i) {
                            ready_.pop_back();
                            readyThreadTickets_.erase(added[i - 1]);
                        }
                        return false;
                    }
                    added.push_back(id);
                }
            } catch (...) {
                // This admission runs on the single scheduler owner. All newly
                // appended entries are still at the queue tail, so roll back
                // the whole batch rather than exposing a partial child set.
                for (size_t i = added.size(); i > 0; --i) {
                    ready_.pop_back();
                    readyThreadTickets_.erase(added[i - 1]);
                }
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
    uint64_t observedLifecycleGeneration_ = 0;
    bool syncDomainResetPending_ = false;
    uint64_t nextQueueTicket_ = 0;
    std::deque<QueueEntry> ready_;
    std::unordered_map<uint64_t, uint64_t> readyThreadTickets_;
    std::deque<uint64_t> pendingReaps_;
    std::unordered_set<uint64_t> pendingReapIds_;
    std::deque<QueueEntry> pendingSyncWakes_;
    std::unordered_map<uint64_t, uint64_t> pendingSyncWakeTickets_;
};

} // namespace peanuts::runtime
