#include "guest_process_sync_runtime.h"
#include "guest_process_scheduler.h"
#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <memory>
#include <vector>

using namespace peanuts::runtime;
using namespace peanuts::cpu;

class SyncBridgeTestExecutor {
public:
    using ThreadRecord = GuestProcessSession::ThreadRecord;
    bool initialize() {
        auto memory = std::make_unique<MappedGuestAddressSpace>(4096);
        if (!memory->map(0x1000, 0x100, GuestMemoryPermission::Read |
                                              GuestMemoryPermission::Write)) return false;
        return session_.create(std::move(memory)) && session_.beginLoading() &&
               session_.finishLoading();
    }
    bool addThread(uint64_t id) {
        A64ThreadState context{};
        context.pc = 0x2000;
        return session_.addThread(id, context);
    }
    bool blockThread(uint64_t id) {
        ThreadRecord record{};
        if (!session_.thread(id, record)) return false;
        record.context.pc = 0x2004;
        record.context.x[0] = 0xAAAAAAAAu;
        ExitRecord exit{};
        exit.kind = ExitKind::SupervisorCall;
        exit.svcNumber = 0x18;
        exit.guestPc = record.context.pc;
        return session_.blockReadyThread(id, record.context, exit);
    }
    GuestProcessSession::State state() const { return session_.state(); }
    bool thread(uint64_t id, ThreadRecord& out) const { return session_.thread(id, out); }
    GuestAddressSpace* addressSpace() { return session_.addressSpace(); }
    bool resumeThreadWithContext(uint64_t id, const A64ThreadState& context) {
        return session_.resumeThreadWithContext(id, context);
    }
    ExitRecord runSlice(uint64_t, uint64_t) {
        ExitRecord exit{};
        exit.kind = ExitKind::InvalidRequest;
        return exit;
    }
private:
    GuestProcessSession session_;
};

int main() {
    using SvcResult = GuestSyncSvcAbi::Result;

    // Handle layout: generation-tagged indices and reserved-bit rejection.
    GuestProcessSyncRuntime runtime;
    GuestProcessSyncRuntime::Handle threadHandle = 0, eventHandle = 0;
    assert(runtime.registerThread(10, threadHandle));
    assert(threadHandle != 0 && (threadHandle & 0xC0000000u) == 0);
    assert(runtime.createEvent(eventHandle));
    assert(runtime.handleTable().isValid(threadHandle));
    assert(runtime.handleTable().isValid(eventHandle));
    std::shared_ptr<GuestSyncObject> resolved;
    assert(runtime.handleTable().get(eventHandle, resolved) ==
           GuestProcessHandleTable::Result::Success);
    assert(resolved->type() == GuestSyncObjectType::Event);
    std::shared_ptr<GuestThreadSyncObject> wrongType;
    assert(runtime.handleTable().getThread(eventHandle, wrongType) ==
           GuestProcessHandleTable::Result::InvalidType);
    assert(runtime.handleTable().get(0xC0000001u, resolved) ==
           GuestProcessHandleTable::Result::InvalidHandle);

    // Close/reuse invalidates the old generation, while in-flight wait references
    // keep the original object alive after its handle is removed.
    GuestProcessSyncRuntime::Handle eventAlias = 0;
    assert(runtime.duplicateHandle(eventHandle, eventAlias));
    auto wait = runtime.waitSynchronization(10, {eventHandle, eventAlias}, 0x1000, 100);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(runtime.pendingWaitCount() == 1);
    assert(runtime.closeHandle(eventHandle));
    assert(!runtime.handleTable().isValid(eventHandle));
    GuestProcessSyncRuntime::Handle reused = 0;
    assert(runtime.createEvent(reused));
    assert(reused != eventHandle);
    assert(runtime.signalObject(eventAlias));
    assert(runtime.queuedCompletionCount() == 1);
    auto completion = runtime.peekCompletion();
    assert(completion && completion->threadId == 10);
    assert(completion->index == 0);
    assert(completion->outputIndexAddress == 0x1000);
    assert(completion->resultCode == static_cast<uint32_t>(SvcResult::Success));
    assert(runtime.signalObject(eventAlias));
    assert(runtime.queuedCompletionCount() == 1);
    assert(runtime.acknowledgeCompletion(completion->sequence));
    assert(!runtime.peekCompletion());
    assert(runtime.pendingWaitCount() == 0);

    // Scheduler delivery writes the wait index and x0 result before changing
    // Blocked -> Ready. The completion remains queued until delivery is acked.
    SyncBridgeTestExecutor executor;
    assert(executor.initialize() && executor.addThread(20) && executor.blockThread(20));
    GuestProcessSyncRuntime schedulerRuntime;
    GuestProcessSyncRuntime::Handle schedulerThreadHandle = 0, schedulerEvent = 0;
    assert(schedulerRuntime.registerThread(20, schedulerThreadHandle));
    assert(schedulerRuntime.createEvent(schedulerEvent));
    wait = schedulerRuntime.waitSynchronization(20, {schedulerEvent}, 0x1000, 500);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(schedulerRuntime.signalObject(schedulerEvent));
    assert(schedulerRuntime.queuedCompletionCount() == 1);
    GuestRoundRobinScheduler<SyncBridgeTestExecutor> scheduler(executor);
    assert(scheduler.deliverSyncCompletions(schedulerRuntime) == 1);
    SyncBridgeTestExecutor::ThreadRecord resumed{};
    assert(executor.thread(20, resumed));
    assert(resumed.state == GuestProcessSession::ThreadState::Ready);
    assert(resumed.context.x[0] == static_cast<uint32_t>(SvcResult::Success));
    assert(scheduler.contains(20) && scheduler.pendingCount() == 1);
    std::array<uint8_t, 4> indexBytes{};
    assert(executor.addressSpace()->read(0x1000, indexBytes.data(), indexBytes.size()));
    assert(indexBytes[0] == 0 && indexBytes[1] == 0 &&
           indexBytes[2] == 0 && indexBytes[3] == 0);
    assert(schedulerRuntime.queuedCompletionCount() == 0);
    assert(scheduler.deliverSyncCompletions(schedulerRuntime) == 0);
    assert(scheduler.pendingCount() == 1);

    // Cancellation of a live wait creates one Cancelled completion. Repeating
    // cancellation after completion sets the thread's pending-cancel bit, which
    // is consumed by the next wait only after signaled and zero-timeout checks.
    GuestProcessSyncRuntime cancelRuntime;
    GuestProcessSyncRuntime::Handle cancelThread = 0, cancelEvent = 0;
    assert(cancelRuntime.registerThread(30, cancelThread));
    assert(cancelRuntime.createEvent(cancelEvent));
    wait = cancelRuntime.waitSynchronization(30, {cancelEvent}, 0x1010, -1);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(cancelRuntime.cancelSynchronization(cancelThread));
    assert(cancelRuntime.queuedCompletionCount() == 1);
    auto cancelled = cancelRuntime.peekCompletion();
    assert(cancelled && cancelled->resultCode == static_cast<uint32_t>(SvcResult::Cancelled));
    assert(cancelRuntime.cancelSynchronization(cancelThread));
    assert(cancelRuntime.acknowledgeCompletion(cancelled->sequence));
    wait = cancelRuntime.waitSynchronization(30, {cancelEvent}, 0x1010, 100);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Completed);
    assert(wait.result == SvcResult::Cancelled);

    // Already-signaled objects and zero timeout win before pending cancellation.
    assert(cancelRuntime.signalObject(cancelEvent));
    assert(cancelRuntime.cancelSynchronization(cancelThread));
    wait = cancelRuntime.waitSynchronization(30, {cancelEvent}, 0x1010, 100);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Completed);
    assert(wait.result == SvcResult::Success && wait.index == 0);
    wait = cancelRuntime.waitSynchronization(30, {cancelEvent}, 0x1010, 0);
    assert(wait.result == SvcResult::Success && wait.index == 0);

    // Timed waits complete once with -1 index and timeout result.
    GuestProcessSyncRuntime timeoutRuntime;
    GuestProcessSyncRuntime::Handle timeoutThread = 0, timeoutEvent = 0;
    assert(timeoutRuntime.registerThread(40, timeoutThread));
    assert(timeoutRuntime.createEvent(timeoutEvent));
    wait = timeoutRuntime.waitSynchronization(40, {timeoutEvent}, 0x1020, 25);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    timeoutRuntime.advanceTime(24);
    assert(timeoutRuntime.queuedCompletionCount() == 0);
    timeoutRuntime.advanceTime(1);
    assert(timeoutRuntime.queuedCompletionCount() == 1);
    auto timedOut = timeoutRuntime.peekCompletion();
    assert(timedOut && timedOut->index == -1);
    assert(timedOut->resultCode == static_cast<uint32_t>(SvcResult::TimedOut));
    timeoutRuntime.advanceTime(100);
    assert(timeoutRuntime.queuedCompletionCount() == 1);
    assert(timeoutRuntime.acknowledgeCompletion(timedOut->sequence));

    // Wait-any preserves caller order; closing a session wakes the waiter and
    // applies the source-mandated SessionClosed -> Success conversion.
    GuestProcessSyncRuntime sessionRuntime;
    GuestProcessSyncRuntime::Handle sessionThread = 0, eventFirst = 0, sessionHandle = 0;
    assert(sessionRuntime.registerThread(50, sessionThread));
    assert(sessionRuntime.createEvent(eventFirst));
    assert(sessionRuntime.createSessionObject(sessionHandle));
    wait = sessionRuntime.waitSynchronization(50, {eventFirst, sessionHandle}, 0x1030, -1);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(sessionRuntime.closeSession(sessionHandle));
    auto closed = sessionRuntime.peekCompletion();
    assert(closed && closed->index == 1);
    assert(closed->resultCode == static_cast<uint32_t>(SvcResult::Success));
    assert(sessionRuntime.acknowledgeCompletion(closed->sequence));

    // Unstarted-thread rollback is limited to the original, uniquely owned
    // handle. A duplicate alias prevents rollback rather than leaving a live
    // handle that points at a removed thread identity.
    GuestProcessSyncRuntime rollbackRuntime;
    GuestProcessSyncRuntime::Handle rollbackThread = 0, rollbackAlias = 0;
    assert(rollbackRuntime.registerThread(70, rollbackThread));
    assert(rollbackRuntime.duplicateHandle(rollbackThread, rollbackAlias));
    uint64_t rollbackId = 0;
    assert(rollbackRuntime.threadIdForHandle(rollbackAlias, rollbackId));
    assert(rollbackId == 70);
    assert(!rollbackRuntime.discardUnstartedThread(70, rollbackThread));
    assert(rollbackRuntime.closeHandle(rollbackAlias));
    assert(rollbackRuntime.discardUnstartedThread(70, rollbackThread));
    assert(!rollbackRuntime.threadHandle(70, rollbackAlias));
    assert(!rollbackRuntime.handleTable().isValid(rollbackThread));

    // A closed original thread handle must not be returned from the runtime's
    // cached thread-ID lookup.
    GuestProcessSyncRuntime staleHandleRuntime;
    GuestProcessSyncRuntime::Handle staleThread = 0, staleLookup = 0;
    assert(staleHandleRuntime.registerThread(71, staleThread));
    assert(staleHandleRuntime.threadHandle(71, staleLookup));
    assert(staleLookup == staleThread);
    assert(staleHandleRuntime.closeHandle(staleThread));
    assert(!staleHandleRuntime.threadHandle(71, staleLookup));
    uint64_t staleThreadId = 0;
    assert(!staleHandleRuntime.threadIdForHandle(staleThread, staleThreadId));

    // Closing the final handle before thread exit retains the internal object
    // until termination; closing it after termination releases it immediately.
    GuestProcessSyncRuntime retiredBeforeExit;
    GuestProcessSyncRuntime::Handle retiredBeforeExitHandle = 0;
    assert(retiredBeforeExit.registerThread(72, retiredBeforeExitHandle));
    assert(retiredBeforeExit.closeHandle(retiredBeforeExitHandle));
    assert(retiredBeforeExit.canTerminateThread(72));
    assert(retiredBeforeExit.terminateThread(72));
    assert(!retiredBeforeExit.canTerminateThread(72));

    GuestProcessSyncRuntime retiredAfterExit;
    GuestProcessSyncRuntime::Handle retiredAfterExitHandle = 0;
    assert(retiredAfterExit.registerThread(73, retiredAfterExitHandle));
    assert(retiredAfterExit.terminateThread(73));
    assert(retiredAfterExit.canTerminateThread(73));
    assert(retiredAfterExit.closeHandle(retiredAfterExitHandle));
    assert(!retiredAfterExit.canTerminateThread(73));

    // Thread objects are waitable. Termination wakes their waiters; reset clears
    // handles, live thread records, pending waits and undelivered completions.
    GuestProcessSyncRuntime threadRuntime;
    GuestProcessSyncRuntime::Handle waiterHandle = 0, targetHandle = 0, neverUsed = 0;
    assert(threadRuntime.registerThread(60, waiterHandle));
    assert(threadRuntime.registerThread(61, targetHandle));
    assert(threadRuntime.waitSynchronization(60, {targetHandle}, 0x1040, -1).disposition ==
           GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(threadRuntime.terminateThread(61));
    assert(threadRuntime.handleTable().isValid(targetHandle));
    GuestProcessSyncRuntime::Handle retainedThreadHandle = 0;
    assert(threadRuntime.threadHandle(61, retainedThreadHandle));
    assert(retainedThreadHandle == targetHandle);
    auto exited = threadRuntime.peekCompletion();
    assert(exited && exited->threadId == 60 && exited->index == 0);
    threadRuntime.reset();
    assert(threadRuntime.handleCount() == 0);
    assert(threadRuntime.pendingWaitCount() == 0);
    assert(threadRuntime.queuedCompletionCount() == 0);
    assert(!threadRuntime.threadHandle(60, neverUsed));

    return 0;
}
