#include "guest_process_sync_runtime.h"
#include "guest_process_scheduler.h"
#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <limits>
#include <memory>
#include <vector>
#include <type_traits>
#include <utility>

using namespace peanuts::runtime;
using namespace peanuts::cpu;

class HandleTableReentrantDestructorProbe final : public GuestSyncObject {
public:
    HandleTableReentrantDestructorProbe(uint64_t objectId,
                                         GuestProcessHandleTable& table,
                                         size_t& observedCount)
        : GuestSyncObject(objectId, GuestSyncObjectType::Event),
          table_(table), observedCount_(observedCount) {}

    ~HandleTableReentrantDestructorProbe() override {
        // This re-enters the table. Destruction while its mutex is held would
        // deadlock; safe removal/reset/get release the object after unlocking.
        observedCount_ = table_.count();
    }

private:
    GuestProcessHandleTable& table_;
    size_t& observedCount_;
};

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
    // Mirror GuestProcessExecutor's bounded address-space access contract.
    // The scheduler must not depend on a raw pointer escaping the callback.
    template <typename Callback>
    bool withAddressSpace(Callback&& callback) {
        using Result = decltype(std::forward<Callback>(callback)(
            std::declval<GuestAddressSpace&>()));
        static_assert(!std::is_reference<Result>::value &&
                          !std::is_pointer<Result>::value,
                      "withAddressSpace callbacks must not return borrowed storage");
        auto* memory = session_.addressSpace();
        if (!memory) return false;
        std::forward<Callback>(callback)(*memory);
        return true;
    }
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

    // Runtime reset must clear objects without reviving a stale guest handle.
    // The table reuses the same slot, but its 15-bit generation advances.
    GuestProcessSyncRuntime resetHandleRuntime;
    GuestProcessSyncRuntime::Handle resetHandlePriorSessionThread = 0;
    assert(resetHandleRuntime.registerThread(71, resetHandlePriorSessionThread));
    resetHandleRuntime.reset();
    assert(resetHandleRuntime.handleCount() == 0);
    assert(!resetHandleRuntime.handleTable().isValid(resetHandlePriorSessionThread));
    GuestProcessSyncRuntime::Handle resetHandleNewSessionThread = 0;
    assert(resetHandleRuntime.registerThread(72, resetHandleNewSessionThread));
    assert(resetHandleNewSessionThread != resetHandlePriorSessionThread);
    assert(!resetHandleRuntime.handleTable().isValid(resetHandlePriorSessionThread));
    uint64_t resetHandleStaleThreadId = 0;
    uint64_t resetHandleCurrentThreadId = 0;
    assert(!resetHandleRuntime.threadIdForHandle(
        resetHandlePriorSessionThread, resetHandleStaleThreadId));
    assert(resetHandleRuntime.threadIdForHandle(
        resetHandleNewSessionThread, resetHandleCurrentThreadId));
    assert(resetHandleCurrentThreadId == 72);
    
    // Phase 1.41: exhaust every non-zero 15-bit linear ID while repeatedly
    // reclaiming the same slot and resetting the table. Reset must not rewind
    // the generation sequence; the stale generation-1 handle stays invalid
    // until the complete ABI generation cycle has elapsed.
    GuestProcessHandleTable generationBoundaryTable;
    auto generationOneObject = std::make_shared<GuestSyncObject>(
        9000, GuestSyncObjectType::Event);
    GuestProcessHandleTable::Handle generationOneStaleHandle = 0;
    assert(generationBoundaryTable.insert(
        generationOneObject, generationOneStaleHandle) ==
        GuestProcessHandleTable::Result::Success);
    assert((generationOneStaleHandle & GuestProcessHandleTable::IndexMask) ==
           GuestProcessHandleTable::MaxTableSize - 1);
    assert(((generationOneStaleHandle >> 15u) &
            GuestProcessHandleTable::LinearIdMask) == 1);
    assert(generationBoundaryTable.remove(generationOneStaleHandle) ==
           GuestProcessHandleTable::Result::Success);
    assert(!generationBoundaryTable.isValid(generationOneStaleHandle));

    auto generationStressObject = std::make_shared<GuestSyncObject>(
        9001, GuestSyncObjectType::Event);
    for (uint32_t generation = 2;
         generation <= GuestProcessHandleTable::LinearIdMask; ++generation) {
        // Reset at a regular cadence as well as reclaiming the slot on every
        // iteration. The generation sequence must survive both operations.
        if (generation % 257u == 0) {
            generationBoundaryTable.reset();
            assert(generationBoundaryTable.count() == 0);
            assert(!generationBoundaryTable.isValid(generationOneStaleHandle));
        }
        GuestProcessHandleTable::Handle currentGenerationHandle = 0xFFFFFFFFu;
        assert(generationBoundaryTable.insert(
            generationStressObject, currentGenerationHandle) ==
            GuestProcessHandleTable::Result::Success);
        assert((currentGenerationHandle & GuestProcessHandleTable::IndexMask) ==
               GuestProcessHandleTable::MaxTableSize - 1);
        assert(((currentGenerationHandle >> 15u) &
                GuestProcessHandleTable::LinearIdMask) == generation);
        assert(currentGenerationHandle != generationOneStaleHandle);
        assert(!generationBoundaryTable.isValid(generationOneStaleHandle));
        assert(generationBoundaryTable.remove(currentGenerationHandle) ==
               GuestProcessHandleTable::Result::Success);
        assert(generationBoundaryTable.count() == 0);
    }

    // The ABI has no additional epoch bits: after all 32,767 non-zero IDs
    // have been consumed, Atmosphere-compatible allocation wraps to 1. This
    // proves the exact boundary rather than claiming unlimited stale-handle
    // protection. The old numeric value can then resolve to a new object.
    generationBoundaryTable.reset();
    auto postWrapObject = std::make_shared<GuestSyncObject>(
        9002, GuestSyncObjectType::Event);
    GuestProcessHandleTable::Handle postWrapHandle = 0;
    assert(generationBoundaryTable.insert(postWrapObject, postWrapHandle) ==
           GuestProcessHandleTable::Result::Success);
    assert(postWrapHandle == generationOneStaleHandle);
    std::shared_ptr<GuestSyncObject> postWrapResolved;
    assert(generationBoundaryTable.get(
        generationOneStaleHandle, postWrapResolved) ==
        GuestProcessHandleTable::Result::Success);
    assert(postWrapResolved == postWrapObject);
    assert(generationBoundaryTable.remove(postWrapHandle) ==
           GuestProcessHandleTable::Result::Success);
    assert(!generationBoundaryTable.isValid(generationOneStaleHandle));
    assert(generationBoundaryTable.count() == 0);

    // Phase 1.42: Atmosphere initializes the free list with the highest table
    // index first, then walks down. FreeEntry pushes a reclaimed index to the
    // head, so the most recently removed slot is reused first.
    GuestProcessHandleTable allocationOrderTable;
    auto allocationOrderObjectA = std::make_shared<GuestSyncObject>(
        9100, GuestSyncObjectType::Event);
    auto allocationOrderObjectB = std::make_shared<GuestSyncObject>(
        9101, GuestSyncObjectType::Event);
    auto allocationOrderObjectC = std::make_shared<GuestSyncObject>(
        9102, GuestSyncObjectType::Event);
    GuestProcessHandleTable::Handle allocationOrderA = 0;
    GuestProcessHandleTable::Handle allocationOrderB = 0;
    GuestProcessHandleTable::Handle allocationOrderC = 0;
    assert(allocationOrderTable.insert(allocationOrderObjectA, allocationOrderA) ==
           GuestProcessHandleTable::Result::Success);
    assert(allocationOrderTable.insert(allocationOrderObjectB, allocationOrderB) ==
           GuestProcessHandleTable::Result::Success);
    assert((allocationOrderA & GuestProcessHandleTable::IndexMask) ==
           GuestProcessHandleTable::MaxTableSize - 1);
    assert((allocationOrderB & GuestProcessHandleTable::IndexMask) ==
           GuestProcessHandleTable::MaxTableSize - 2);
    assert(allocationOrderTable.remove(allocationOrderA) ==
           GuestProcessHandleTable::Result::Success);
    assert(allocationOrderTable.insert(allocationOrderObjectC, allocationOrderC) ==
           GuestProcessHandleTable::Result::Success);
    assert((allocationOrderC & GuestProcessHandleTable::IndexMask) ==
           (allocationOrderA & GuestProcessHandleTable::IndexMask));
    assert(allocationOrderC != allocationOrderA);
    assert(!allocationOrderTable.isValid(allocationOrderA));
    for (const auto handle : {allocationOrderB, allocationOrderC})
        assert(allocationOrderTable.remove(handle) ==
               GuestProcessHandleTable::Result::Success);
    assert(allocationOrderTable.count() == 0);

    // The Phase 1.41 generation-wrap regression now exercises the same
    // Atmosphere-compatible first slot (MaxTableSize - 1), not slot zero.
    GuestProcessHandleTable typedTable;
    auto enumOnlyThread = std::make_shared<GuestSyncObject>(
        9200, GuestSyncObjectType::Thread);
    auto enumOnlyProcess = std::make_shared<GuestSyncObject>(
        9201, GuestSyncObjectType::Process);
    GuestProcessHandleTable::Handle enumOnlyThreadHandle = 0;
    GuestProcessHandleTable::Handle enumOnlyProcessHandle = 0;
    assert(typedTable.insert(enumOnlyThread, enumOnlyThreadHandle) ==
           GuestProcessHandleTable::Result::Success);
    assert(typedTable.insert(enumOnlyProcess, enumOnlyProcessHandle) ==
           GuestProcessHandleTable::Result::Success);
    auto typedThreadSentinel = std::make_shared<GuestThreadSyncObject>(9202, 92);
    auto typedProcessSentinel = std::make_shared<GuestProcessSyncObject>(9203, 93);
    std::shared_ptr<GuestThreadSyncObject> typedThreadOut = typedThreadSentinel;
    std::shared_ptr<GuestProcessSyncObject> typedProcessOut = typedProcessSentinel;
    assert(typedTable.getThread(enumOnlyThreadHandle, typedThreadOut) ==
           GuestProcessHandleTable::Result::InvalidType);
    assert(typedThreadOut == typedThreadSentinel);
    assert(typedTable.getProcess(enumOnlyProcessHandle, typedProcessOut) ==
           GuestProcessHandleTable::Result::InvalidType);
    assert(typedProcessOut == typedProcessSentinel);
    GuestProcessHandleTable::Handle enumOnlyThreadLookup = 0xFFFFFFFFu;
    assert(!typedTable.findThreadHandle(9200, enumOnlyThreadLookup));
    assert(enumOnlyThreadLookup == 0);
    assert(typedTable.remove(enumOnlyThreadHandle) ==
           GuestProcessHandleTable::Result::Success);
    assert(typedTable.remove(enumOnlyProcessHandle) ==
           GuestProcessHandleTable::Result::Success);

    // Runtime dispatch must also validate the concrete object type. The
    // close path and ResetSignal path previously repeated enum-based static
    // downcasts even after the table's typed getters were hardened.
    GuestProcessSyncRuntime enumDispatchRuntime;
    auto runtimeEnumOnlyThread = std::make_shared<GuestSyncObject>(
        9250, GuestSyncObjectType::Thread);
    auto runtimeEnumOnlyProcess = std::make_shared<GuestSyncObject>(
        9251, GuestSyncObjectType::Process);
    GuestProcessSyncRuntime::Handle runtimeEnumThreadHandle = 0;
    GuestProcessSyncRuntime::Handle runtimeEnumProcessHandle = 0;
    assert(enumDispatchRuntime.handleTable().insert(
        runtimeEnumOnlyThread, runtimeEnumThreadHandle) ==
        GuestProcessHandleTable::Result::Success);
    assert(enumDispatchRuntime.handleTable().insert(
        runtimeEnumOnlyProcess, runtimeEnumProcessHandle) ==
        GuestProcessHandleTable::Result::Success);
    assert(enumDispatchRuntime.resetSignal(runtimeEnumProcessHandle) ==
           SvcResult::InvalidHandle);
    assert(enumDispatchRuntime.closeHandle(runtimeEnumThreadHandle));
    assert(enumDispatchRuntime.closeHandle(runtimeEnumProcessHandle));
    assert(enumDispatchRuntime.handleCount() == 0);

    // Multiple handle resolution is all-or-nothing: an invalid later handle
    // must not overwrite an earlier caller output, and every valid handle is
    // snapshotted under one table lock. Duplicate inputs remain valid aliases.
    GuestProcessHandleTable batchTable;
    auto batchObject = std::make_shared<GuestSyncObject>(
        9300, GuestSyncObjectType::Event);
    auto batchSentinel = std::make_shared<GuestSyncObject>(
        9301, GuestSyncObjectType::Event);
    GuestProcessHandleTable::Handle batchHandle = 0;
    assert(batchTable.insert(batchObject, batchHandle) ==
           GuestProcessHandleTable::Result::Success);
    std::array<GuestProcessHandleTable::Handle, 2> invalidBatch{{
        batchHandle, 0xFFFFFFFFu}};
    std::array<std::shared_ptr<GuestSyncObject>,
               GuestSyncSvcAbi::MaxWaitHandles> batchOutput{};
    batchOutput[0] = batchSentinel;
    batchOutput[1] = batchSentinel;
    assert(batchTable.getSynchronizationObjects(
        invalidBatch.data(), invalidBatch.size(), batchOutput) ==
        GuestProcessHandleTable::Result::InvalidHandle);
    assert(batchOutput[0] == batchSentinel && batchOutput[1] == batchSentinel);
    std::array<GuestProcessHandleTable::Handle, 2> duplicateBatch{{
        batchHandle, batchHandle}};
    assert(batchTable.getSynchronizationObjects(
        duplicateBatch.data(), duplicateBatch.size(), batchOutput) ==
        GuestProcessHandleTable::Result::Success);
    assert(batchOutput[0] == batchObject && batchOutput[1] == batchObject);
    assert(batchTable.getSynchronizationObjects(
        nullptr, 1, batchOutput) == GuestProcessHandleTable::Result::OutOfRange);
    assert(batchTable.getSynchronizationObjects(
        duplicateBatch.data(), GuestSyncSvcAbi::MaxWaitHandles + 1,
        batchOutput) == GuestProcessHandleTable::Result::OutOfRange);
    assert(batchTable.getSynchronizationObjects(nullptr, 0, batchOutput) ==
           GuestProcessHandleTable::Result::Success);
    assert(batchTable.remove(batchHandle) ==
           GuestProcessHandleTable::Result::Success);
    batchOutput[0].reset();
    batchOutput[1].reset();
    assert(batchTable.count() == 0);

    // Releasing objects under the table mutex is unsafe because a derived
    // destructor can re-enter table APIs. Exercise Remove and Reset with a
    // destructor that calls count(); it must run after the lock is released.
    GuestProcessHandleTable removeReleaseTable;
    size_t removeDestructorObservedCount = std::numeric_limits<size_t>::max();
    auto removeReleaseObject = std::make_shared<HandleTableReentrantDestructorProbe>(
        9400, removeReleaseTable, removeDestructorObservedCount);
    GuestProcessHandleTable::Handle removeReleaseHandle = 0;
    assert(removeReleaseTable.insert(removeReleaseObject, removeReleaseHandle) ==
           GuestProcessHandleTable::Result::Success);
    removeReleaseObject.reset();
    assert(removeReleaseTable.remove(removeReleaseHandle) ==
           GuestProcessHandleTable::Result::Success);
    assert(removeDestructorObservedCount == 0);

    GuestProcessHandleTable resetReleaseTable;
    size_t resetDestructorObservedCount = std::numeric_limits<size_t>::max();
    auto resetReleaseObject = std::make_shared<HandleTableReentrantDestructorProbe>(
        9401, resetReleaseTable, resetDestructorObservedCount);
    GuestProcessHandleTable::Handle resetReleaseHandle = 0;
    assert(resetReleaseTable.insert(resetReleaseObject, resetReleaseHandle) ==
           GuestProcessHandleTable::Result::Success);
    resetReleaseObject.reset();
    resetReleaseTable.reset();
    assert(resetDestructorObservedCount == 0);

    // Replacing get()'s output can release its previous final reference.
    // That destructor must also run outside the table mutex.
    GuestProcessHandleTable getReleaseTable;
    size_t getDestructorObservedCount = std::numeric_limits<size_t>::max();
    auto getReleaseObject = std::make_shared<HandleTableReentrantDestructorProbe>(
        9402, getReleaseTable, getDestructorObservedCount);
    GuestProcessHandleTable::Handle getReleaseHandle = 0;
    assert(getReleaseTable.insert(getReleaseObject, getReleaseHandle) ==
           GuestProcessHandleTable::Result::Success);
    getReleaseObject.reset();
    std::shared_ptr<GuestSyncObject> getOutput;
    assert(getReleaseTable.get(getReleaseHandle, getOutput) ==
           GuestProcessHandleTable::Result::Success);
    assert(getReleaseTable.remove(getReleaseHandle) ==
           GuestProcessHandleTable::Result::Success);
    auto getReplacementObject = std::make_shared<GuestSyncObject>(
        9403, GuestSyncObjectType::Event);
    GuestProcessHandleTable::Handle getReplacementHandle = 0;
    assert(getReleaseTable.insert(getReplacementObject, getReplacementHandle) ==
           GuestProcessHandleTable::Result::Success);
    assert(getReleaseTable.get(getReplacementHandle, getOutput) ==
           GuestProcessHandleTable::Result::Success);
    assert(getDestructorObservedCount == 1);
    assert(getReleaseTable.remove(getReplacementHandle) ==
           GuestProcessHandleTable::Result::Success);
    getOutput.reset();

    // ResetSignal has stricter ReadableEvent semantics than ClearEvent:
    // unsignaled ReadableEvent -> InvalidState; signaled -> Success.
    GuestProcessSyncRuntime::Handle eventWrite = 0, eventRead = 0;
    assert(runtime.createEventPair(eventWrite, eventRead) ==
           GuestProcessHandleTable::Result::Success);
    assert(runtime.resetSignal(eventRead) == SvcResult::InvalidState);
    assert(runtime.resetSignal(eventWrite) == SvcResult::InvalidHandle);
    assert(runtime.signalEvent(eventWrite) == SvcResult::Success);
    assert(runtime.resetSignal(eventRead) == SvcResult::Success);
    assert(runtime.resetSignal(eventRead) == SvcResult::InvalidState);
    // ClearEvent remains idempotent and accepts either side of an event pair.
    assert(runtime.clearEvent(eventRead) == SvcResult::Success);
    assert(runtime.clearEvent(eventWrite) == SvcResult::Success);
    assert(runtime.closeHandle(eventWrite));
    assert(runtime.closeHandle(eventRead));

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
    assert(!retiredAfterExit.canTerminateThread(73));
    assert(retiredAfterExit.closeHandle(retiredAfterExitHandle));
    assert(!retiredAfterExit.canTerminateThread(73));

    // A terminated thread handle remains valid and waitable, but the dead
    // thread identity cannot submit a new wait.
    GuestProcessSyncRuntime exitedCallerRuntime;
    GuestProcessSyncRuntime::Handle exitedCallerHandle = 0, exitedCallerEvent = 0;
    assert(exitedCallerRuntime.registerThread(74, exitedCallerHandle));
    assert(exitedCallerRuntime.createEvent(exitedCallerEvent));
    assert(exitedCallerRuntime.terminateThread(74));
    assert(exitedCallerRuntime.handleTable().isValid(exitedCallerHandle));
    const auto rejectedWait = exitedCallerRuntime.waitSynchronization(
        74, {exitedCallerEvent}, 0x1050, -1);
    assert(rejectedWait.disposition == GuestProcessSyncRuntime::WaitDisposition::InvalidState);
    assert(rejectedWait.result == SvcResult::InvalidState);
    assert(exitedCallerRuntime.cancelSynchronization(exitedCallerHandle));
    assert(!exitedCallerRuntime.canTerminateThread(74));

    // Repeated alias creation and closure must not leak handle slots or revive
    // any prior generation, including after the underlying thread has exited.
    for (uint32_t i = 0; i < 4096; ++i) {
        GuestProcessSyncRuntime::Handle alias = 0;
        assert(exitedCallerRuntime.duplicateHandle(exitedCallerHandle, alias));
        assert(alias != 0 && exitedCallerRuntime.handleTable().isValid(alias));
        std::shared_ptr<GuestThreadSyncObject> aliasObject;
        assert(exitedCallerRuntime.handleTable().getThread(alias, aliasObject) ==
               GuestProcessHandleTable::Result::Success);
        assert(aliasObject->isSignaled());
        assert(exitedCallerRuntime.closeHandle(alias));
        assert(!exitedCallerRuntime.handleTable().isValid(alias));
    }
    assert(exitedCallerRuntime.handleCount() == 2);
    assert(exitedCallerRuntime.closeHandle(exitedCallerHandle));
    assert(exitedCallerRuntime.closeHandle(exitedCallerEvent));
    assert(exitedCallerRuntime.handleCount() == 0);

    // Cancellation racing with thread exit may leave one already-queued
    // completion for the now-dead caller, but exit must not create a duplicate.
    GuestProcessSyncRuntime cancelExitRuntime;
    GuestProcessSyncRuntime::Handle cancelExitThread = 0, cancelExitEvent = 0;
    assert(cancelExitRuntime.registerThread(75, cancelExitThread));
    assert(cancelExitRuntime.createEvent(cancelExitEvent));
    assert(cancelExitRuntime.waitSynchronization(
        75, {cancelExitEvent}, 0x1054, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(cancelExitRuntime.cancelSynchronization(cancelExitThread));
    const auto pendingCancel = cancelExitRuntime.peekCompletion();
    assert(pendingCancel && pendingCancel->resultCode ==
           static_cast<uint32_t>(SvcResult::Cancelled));
    assert(cancelExitRuntime.terminateThread(75));
    assert(cancelExitRuntime.pendingWaitCount() == 0);
    assert(cancelExitRuntime.queuedCompletionCount() == 1);
    assert(!cancelExitRuntime.canTerminateThread(75));
    assert(cancelExitRuntime.acknowledgeCompletion(pendingCancel->sequence));
    assert(cancelExitRuntime.closeHandle(cancelExitThread));
    assert(cancelExitRuntime.closeHandle(cancelExitEvent));
    assert(cancelExitRuntime.handleCount() == 0);

    // Process shutdown can occur with waiters, ready threads and a never-started
    // thread coexisting. It drops all in-process waits/completions, signals all
    // thread objects, and retains open thread handles until CloseHandle/reset.
    GuestProcessSession shutdownSession;
    auto shutdownMemory = std::make_unique<MappedGuestAddressSpace>(4096);
    assert(shutdownSession.create(std::move(shutdownMemory)));
    assert(shutdownSession.beginLoading() && shutdownSession.finishLoading());
    A64ThreadState shutdownContext{};
    shutdownContext.pc = 0x4000;
    assert(shutdownSession.addThread(80, shutdownContext, GuestProcessSession::ThreadState::Ready));
    assert(shutdownSession.addThread(81, shutdownContext, GuestProcessSession::ThreadState::Initialized));
    assert(shutdownSession.addThread(82, shutdownContext, GuestProcessSession::ThreadState::Ready));
    ExitRecord shutdownWaitExit{};
    shutdownWaitExit.kind = ExitKind::SupervisorCall;
    shutdownWaitExit.svcNumber = 0x18;
    shutdownWaitExit.guestPc = shutdownContext.pc;
    assert(shutdownSession.blockReadyThread(82, shutdownContext, shutdownWaitExit));

    GuestProcessSyncRuntime shutdownRuntime;
    GuestProcessSyncRuntime::Handle shutdownWaiter = 0, shutdownInitialized = 0;
    GuestProcessSyncRuntime::Handle shutdownBlocked = 0, shutdownEvent = 0;
    assert(shutdownRuntime.registerThread(80, shutdownWaiter));
    assert(shutdownRuntime.registerThread(81, shutdownInitialized));
    assert(shutdownRuntime.registerThread(82, shutdownBlocked));
    assert(shutdownRuntime.createEvent(shutdownEvent));
    assert(shutdownRuntime.waitSynchronization(
        80, {shutdownInitialized}, 0x1060, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(shutdownRuntime.waitSynchronization(
        82, {shutdownEvent}, 0x1064, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(shutdownRuntime.pendingWaitCount() == 2);
    assert(shutdownSession.requestStop());
    assert(shutdownSession.state() == GuestProcessSession::State::Stopped);
    for (uint64_t id : {80u, 81u, 82u}) {
        GuestProcessSession::ThreadRecord stopped{};
        assert(shutdownSession.thread(id, stopped));
        assert(stopped.state == GuestProcessSession::ThreadState::Exited);
    }
    shutdownRuntime.terminateAllThreads();
    assert(shutdownRuntime.pendingWaitCount() == 0);
    assert(shutdownRuntime.queuedCompletionCount() == 0);
    assert(!shutdownRuntime.canTerminateThread(80));
    assert(!shutdownRuntime.canTerminateThread(81));
    assert(!shutdownRuntime.canTerminateThread(82));
    for (auto handle : {shutdownWaiter, shutdownInitialized, shutdownBlocked}) {
        std::shared_ptr<GuestThreadSyncObject> object;
        assert(shutdownRuntime.handleTable().getThread(handle, object) ==
               GuestProcessHandleTable::Result::Success);
        assert(object->isSignaled());
    }
    const auto stoppedWait = shutdownRuntime.waitSynchronization(
        80, {shutdownEvent}, 0x1068, -1);
    assert(stoppedWait.disposition == GuestProcessSyncRuntime::WaitDisposition::InvalidState);
    assert(shutdownRuntime.closeHandle(shutdownWaiter));
    assert(shutdownRuntime.closeHandle(shutdownInitialized));
    assert(shutdownRuntime.closeHandle(shutdownBlocked));
    assert(shutdownRuntime.closeHandle(shutdownEvent));
    assert(shutdownRuntime.handleCount() == 0);

    // Thread objects are waitable. Individual termination wakes their waiters;
    // a full reset clears retained handles, live thread records and completions.
    GuestProcessSyncRuntime threadRuntime;
    GuestProcessSyncRuntime::Handle waiterHandle = 0, targetHandle = 0, neverUsed = 0;
    assert(threadRuntime.registerThread(60, waiterHandle));
    assert(threadRuntime.registerThread(61, targetHandle));
    GuestProcessSyncRuntime::Handle targetAlias = 0;
    assert(threadRuntime.duplicateHandle(targetHandle, targetAlias));
    // Closing the original handle must re-home the internal lookup to the
    // surviving duplicate, not make a still-live thread unaddressable.
    assert(threadRuntime.closeHandle(targetHandle));
    assert(!threadRuntime.handleTable().isValid(targetHandle));
    assert(threadRuntime.handleTable().isValid(targetAlias));
    GuestProcessSyncRuntime::Handle retainedThreadHandle = 0;
    assert(threadRuntime.threadHandle(61, retainedThreadHandle));
    assert(retainedThreadHandle == targetAlias);
    uint64_t aliasThreadId = 0;
    assert(threadRuntime.threadIdForHandle(targetAlias, aliasThreadId));
    assert(aliasThreadId == 61);
    assert(threadRuntime.waitSynchronization(60, {targetAlias}, 0x1040, -1).disposition ==
           GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(threadRuntime.terminateThread(61));
    assert(threadRuntime.handleTable().isValid(targetAlias));
    auto exited = threadRuntime.peekCompletion();
    assert(exited && exited->threadId == 60 && exited->index == 0);
    assert(threadRuntime.closeHandle(targetAlias));
    assert(!threadRuntime.threadHandle(61, neverUsed));
    threadRuntime.reset();
    assert(threadRuntime.handleCount() == 0);
    assert(threadRuntime.pendingWaitCount() == 0);
    assert(threadRuntime.queuedCompletionCount() == 0);
    assert(!threadRuntime.threadHandle(60, neverUsed));

    // Handle allocation failures clear every output and event-pair insertion
    // rolls back the first slot when the second slot cannot be allocated.
    GuestProcessSyncRuntime fullTableRuntime;
    GuestProcessSyncRuntime::Handle fullThread = 0;
    assert(fullTableRuntime.registerThread(90, fullThread));
    std::vector<GuestProcessSyncRuntime::Handle> fullTableEvents;
    while (fullTableRuntime.handleCount() < GuestProcessHandleTable::MaxTableSize) {
        GuestProcessSyncRuntime::Handle event = 0xDEADBEEFu;
        assert(fullTableRuntime.createEvent(event));
        assert(event != 0);
        fullTableEvents.push_back(event);
    }
    GuestProcessSyncRuntime::Handle overflowEvent = 0xA5A5A5A5u;
    assert(!fullTableRuntime.createEvent(overflowEvent));
    assert(overflowEvent == 0);
    GuestProcessSyncRuntime::Handle overflowProcess = 0xA5A5A5A5u;
    uint64_t overflowProcessId = 0xA5A5A5A5A5A5A5A5ull;
    assert(!fullTableRuntime.createProcessObject(overflowProcess, overflowProcessId));
    assert(overflowProcess == 0 && overflowProcessId == 0);
    assert(fullTableRuntime.processCount() == 0);
    GuestProcessSyncRuntime::Handle overflowThread = 0xA5A5A5A5u;
    assert(!fullTableRuntime.registerThread(91, overflowThread));
    assert(overflowThread == 0);
    GuestProcessSyncRuntime::Handle duplicateOutput = 0xA5A5A5A5u;
    assert(!fullTableRuntime.duplicateHandle(0xFFFFFFFFu, duplicateOutput));
    assert(duplicateOutput == 0);

    assert(fullTableRuntime.closeHandle(fullTableEvents.back()));
    fullTableEvents.pop_back();
    GuestProcessSyncRuntime::Handle pairWrite = 0xAAAAu;
    GuestProcessSyncRuntime::Handle pairRead = 0xBBBBu;
    const size_t beforePair = fullTableRuntime.handleCount();
    const auto pairResult = fullTableRuntime.createEventPair(pairWrite, pairRead);
    assert(pairResult == GuestProcessHandleTable::Result::OutOfHandles);
    assert(pairWrite == 0 && pairRead == 0);
    assert(fullTableRuntime.handleCount() == beforePair);

    for (auto handle : fullTableEvents) assert(fullTableRuntime.closeHandle(handle));
    assert(fullTableRuntime.closeHandle(fullThread));
    assert(fullTableRuntime.handleCount() == 0);


    // Wait registration is atomic across pendingWaits_ and every object
    // backlink. Simulate allocation failure after the first link and verify
    // that no partial waiter registration survives or blocks a retry.
    GuestProcessSyncRuntime registrationRuntime;
    GuestProcessSyncRuntime::Handle registrationThread = 0;
    GuestProcessSyncRuntime::Handle firstWrite = 0, firstRead = 0;
    GuestProcessSyncRuntime::Handle secondWrite = 0, secondRead = 0;
    assert(registrationRuntime.registerThread(100, registrationThread));
    assert(registrationRuntime.createEventPair(firstWrite, firstRead) ==
           GuestProcessHandleTable::Result::Success);
    assert(registrationRuntime.createEventPair(secondWrite, secondRead) ==
           GuestProcessHandleTable::Result::Success);
    registrationRuntime.failWaitRegistrationAfterLinksForTesting(1);
    wait = registrationRuntime.waitSynchronization(
        100, {firstRead, secondRead}, 0x1070, -1);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::ResourceFailure);
    assert(wait.result == SvcResult::OutOfResource && !wait.writeIndex);
    assert(registrationRuntime.pendingWaitCount() == 0);
    assert(registrationRuntime.queuedCompletionCount() == 0);
    assert(registrationRuntime.waiterLinkCountForTesting(firstRead) == 0);
    assert(registrationRuntime.waiterLinkCountForTesting(secondRead) == 0);
    // The same thread can immediately submit a fresh wait after rollback.
    wait = registrationRuntime.waitSynchronization(
        100, {secondRead}, 0x1074, -1);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(registrationRuntime.pendingWaitCount() == 1);
    assert(registrationRuntime.waiterLinkCountForTesting(secondRead) == 1);
    assert(registrationRuntime.signalEvent(secondWrite) == SvcResult::Success);
    auto registered = registrationRuntime.peekCompletion();
    assert(registered && registered->threadId == 100 && registered->index == 0);
    assert(registrationRuntime.pendingWaitCount() == 0);
    assert(registrationRuntime.waiterLinkCountForTesting(secondRead) == 0);
    assert(registrationRuntime.acknowledgeCompletion(registered->sequence));
    for (auto handle : {registrationThread, firstWrite, firstRead, secondWrite, secondRead})
        assert(registrationRuntime.closeHandle(handle));
    assert(registrationRuntime.handleCount() == 0);

    // Multiple blocked threads must be completable without allocating at
    // notification time. The reservation invariant covers every outstanding
    // wait, and completion publication keeps registration order.
    GuestProcessSyncRuntime multiWaitRuntime;
    GuestProcessSyncRuntime::Handle multiThreadA = 0, multiThreadB = 0;
    GuestProcessSyncRuntime::Handle multiWrite = 0, multiRead = 0;
    assert(multiWaitRuntime.registerThread(110, multiThreadA));
    assert(multiWaitRuntime.registerThread(111, multiThreadB));
    assert(multiWaitRuntime.createEventPair(multiWrite, multiRead) ==
           GuestProcessHandleTable::Result::Success);
    wait = multiWaitRuntime.waitSynchronization(110, {multiRead}, 0x1080, -1);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    wait = multiWaitRuntime.waitSynchronization(111, {multiRead}, 0x1084, -1);
    assert(wait.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(multiWaitRuntime.completionCapacityForTesting() >=
           multiWaitRuntime.pendingWaitCount() +
           multiWaitRuntime.queuedCompletionCount());
    assert(multiWaitRuntime.signalEvent(multiWrite) == SvcResult::Success);
    assert(multiWaitRuntime.pendingWaitCount() == 0);
    assert(multiWaitRuntime.queuedCompletionCount() == 2);
    assert(multiWaitRuntime.waiterLinkCountForTesting(multiRead) == 0);
    auto firstCompletion = multiWaitRuntime.peekCompletion();
    assert(firstCompletion && firstCompletion->threadId == 110);
    const uint64_t firstSequence = firstCompletion->sequence;
    assert(multiWaitRuntime.acknowledgeCompletion(firstSequence));
    auto secondCompletion = multiWaitRuntime.peekCompletion();
    assert(secondCompletion && secondCompletion->threadId == 111);
    assert(secondCompletion->sequence > firstSequence);
    assert(multiWaitRuntime.acknowledgeCompletion(secondCompletion->sequence));
    for (auto handle : {multiThreadA, multiThreadB, multiWrite, multiRead})
        assert(multiWaitRuntime.closeHandle(handle));
    assert(multiWaitRuntime.handleCount() == 0);

    // A timeout sweep can remove multiple pending waits during one map walk
    // without a scratch allocation or iterator invalidation.
    GuestProcessSyncRuntime multiTimeoutRuntime;
    GuestProcessSyncRuntime::Handle timeoutThreadA = 0, timeoutThreadB = 0;
    GuestProcessSyncRuntime::Handle timeoutWrite = 0, timeoutRead = 0;
    assert(multiTimeoutRuntime.registerThread(112, timeoutThreadA));
    assert(multiTimeoutRuntime.registerThread(113, timeoutThreadB));
    assert(multiTimeoutRuntime.createEventPair(timeoutWrite, timeoutRead) ==
           GuestProcessHandleTable::Result::Success);
    assert(multiTimeoutRuntime.waitSynchronization(
        112, {timeoutRead}, 0x1088, 5).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(multiTimeoutRuntime.waitSynchronization(
        113, {timeoutRead}, 0x108C, 5).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    multiTimeoutRuntime.advanceTime(5);
    assert(multiTimeoutRuntime.pendingWaitCount() == 0);
    assert(multiTimeoutRuntime.queuedCompletionCount() == 2);
    auto timeoutCompletionA = multiTimeoutRuntime.peekCompletion();
    assert(timeoutCompletionA &&
           timeoutCompletionA->resultCode == static_cast<uint32_t>(SvcResult::TimedOut));
    assert(multiTimeoutRuntime.acknowledgeCompletion(timeoutCompletionA->sequence));
    auto timeoutCompletionB = multiTimeoutRuntime.peekCompletion();
    assert(timeoutCompletionB &&
           timeoutCompletionB->resultCode == static_cast<uint32_t>(SvcResult::TimedOut));
    assert(multiTimeoutRuntime.acknowledgeCompletion(timeoutCompletionB->sequence));
    for (auto handle : {timeoutThreadA, timeoutThreadB, timeoutWrite, timeoutRead})
        assert(multiTimeoutRuntime.closeHandle(handle));
    assert(multiTimeoutRuntime.handleCount() == 0);

    // Process synchronization objects have a lifecycle separate from their
    // resettable state-change notification. Exited is permanently signaled.
    GuestProcessSyncRuntime processRuntime;
    GuestProcessSyncRuntime::Handle processWaiter = 0, processImmediateWaiter = 0;
    GuestProcessSyncRuntime::Handle processHandle = 0, processAlias = 0;
    uint64_t processId = 0, aliasProcessId = 0;
    assert(processRuntime.registerThread(200, processWaiter));
    assert(processRuntime.registerThread(201, processImmediateWaiter));
    assert(processRuntime.createProcessObject(processHandle, processId));
    assert(processId != 0 && processRuntime.processCount() == 1);
    assert(processRuntime.duplicateHandle(processHandle, processAlias));
    assert(processRuntime.processIdForHandle(processAlias, aliasProcessId));
    assert(aliasProcessId == processId);

    std::shared_ptr<GuestProcessSyncObject> processObject;
    assert(processRuntime.handleTable().getProcess(processHandle, processObject) ==
           GuestProcessHandleTable::Result::Success);
    assert(processObject->processState() == GuestProcessSyncObject::State::Created);
    assert(!processObject->isSignaled());
    // A created process with no state-change notification is not resettable.
    assert(processRuntime.resetSignal(processHandle) == SvcResult::InvalidState);

    // Starting the process is a real Created -> Running transition and
    // publishes one resettable notification shared by both handle aliases.
    assert(processRuntime.startProcess(processHandle));
    assert(!processRuntime.startProcess(processAlias));
    assert(processObject->processState() == GuestProcessSyncObject::State::Running);
    assert(processObject->isSignaled());
    assert(processRuntime.resetSignal(processAlias) == SvcResult::Success);
    assert(!processObject->isSignaled());
    assert(processRuntime.resetSignal(processHandle) == SvcResult::InvalidState);

    // A blocked waiter retains the process object even if the handle used to
    // submit the wait is closed; a duplicated alias can still drive its exit.
    assert(processRuntime.waitSynchronization(
        200, {processHandle}, 0x1090, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(processRuntime.pendingWaitCount() == 1);
    assert(processRuntime.closeHandle(processHandle));
    assert(!processRuntime.handleTable().isValid(processHandle));
    assert(processRuntime.handleTable().isValid(processAlias));

    assert(processRuntime.terminateProcess(processAlias));
    assert(processObject->processState() == GuestProcessSyncObject::State::Exited);
    assert(processObject->isSignaled());
    assert(processRuntime.pendingWaitCount() == 0);
    assert(processRuntime.queuedCompletionCount() == 1);
    auto processExitCompletion = processRuntime.peekCompletion();
    assert(processExitCompletion && processExitCompletion->threadId == 200);
    assert(processExitCompletion->resultCode ==
           static_cast<uint32_t>(SvcResult::Success));

    // Repeated exit and attempts to clear/restart an exited process cannot
    // revive it or publish another completion.
    assert(!processRuntime.terminateProcess(processAlias));
    assert(!processRuntime.startProcess(processAlias));
    assert(processRuntime.resetSignal(processAlias) == SvcResult::InvalidState);
    assert(processObject->isSignaled());
    assert(processRuntime.queuedCompletionCount() == 1);
    assert(processRuntime.acknowledgeCompletion(processExitCompletion->sequence));

    // Every alias observes the permanent exited signal. A future wait completes
    // immediately, and closing one alias does not invalidate the other.
    auto exitedProcessWait = processRuntime.waitSynchronization(
        201, {processAlias}, 0x1094, -1);
    assert(exitedProcessWait.disposition ==
           GuestProcessSyncRuntime::WaitDisposition::Completed);
    assert(exitedProcessWait.result == SvcResult::Success);
    assert(exitedProcessWait.index == 0);
    assert(processRuntime.closeHandle(processAlias));
    assert(!processRuntime.handleTable().isValid(processAlias));
    assert(!processRuntime.handleTable().isValid(processHandle));
    assert(processRuntime.processCount() == 0);
    GuestProcessSyncObject::State missingProcessState{};
    assert(!processRuntime.processStateForId(processId, missingProcessState));
    GuestProcessSyncRuntime::Handle staleProcessHandle = 0xFFFFFFFFu;
    assert(!processRuntime.openProcessHandle(processId, staleProcessHandle));
    assert(staleProcessHandle == 0);

    assert(processRuntime.terminateThread(200));
    assert(processRuntime.terminateThread(201));
    assert(processRuntime.closeHandle(processWaiter));
    assert(processRuntime.closeHandle(processImmediateWaiter));
    assert(processRuntime.handleCount() == 0);
    assert(processRuntime.pendingWaitCount() == 0);
    assert(processRuntime.queuedCompletionCount() == 0);

    // Process-manager ownership survives the final guest handle while the
    // process is Created/Running, then reclaims the record after terminal exit.
    GuestProcessSyncRuntime ownerRuntime;
    GuestProcessSyncRuntime::Handle ownerHandle = 0, ownerReopened = 0;
    uint64_t ownerProcessId = 0;
    assert(ownerRuntime.createProcessObject(ownerHandle, ownerProcessId));
    assert(ownerProcessId != 0 && ownerRuntime.processCount() == 1);
    assert(ownerRuntime.closeHandle(ownerHandle));
    assert(ownerRuntime.handleCount() == 0);
    assert(ownerRuntime.processCount() == 1);
    GuestProcessSyncObject::State ownerState{};
    assert(ownerRuntime.processStateForId(ownerProcessId, ownerState));
    assert(ownerState == GuestProcessSyncObject::State::Created);

    assert(ownerRuntime.openProcessHandle(ownerProcessId, ownerReopened));
    uint64_t reopenedProcessId = 0;
    assert(ownerRuntime.processIdForHandle(ownerReopened, reopenedProcessId));
    assert(reopenedProcessId == ownerProcessId);
    assert(ownerRuntime.closeHandle(ownerReopened));
    assert(ownerRuntime.processCount() == 1);
    // Manager ownership permits lifecycle transitions without any guest handle.
    assert(ownerRuntime.startProcessById(ownerProcessId));
    assert(ownerRuntime.processStateForId(ownerProcessId, ownerState));
    assert(ownerState == GuestProcessSyncObject::State::Running);
    assert(ownerRuntime.terminateProcessById(ownerProcessId));
    assert(ownerRuntime.processCount() == 0);
    assert(!ownerRuntime.startProcessById(ownerProcessId));
    assert(!ownerRuntime.terminateProcessById(ownerProcessId));
    assert(!ownerRuntime.openProcessHandle(ownerProcessId, ownerReopened));
    assert(ownerReopened == 0 && ownerRuntime.handleCount() == 0);

    // A process waiter retains the process object after every guest process
    // handle closes. PID-based termination still wakes it and then reclaims
    // the now-unreferenced process record.
    GuestProcessSyncRuntime orphanWaitRuntime;
    GuestProcessSyncRuntime::Handle orphanWaiter = 0, orphanProcessHandle = 0;
    uint64_t orphanProcessId = 0;
    assert(orphanWaitRuntime.registerThread(205, orphanWaiter));
    assert(orphanWaitRuntime.createProcessObject(
        orphanProcessHandle, orphanProcessId));
    assert(orphanWaitRuntime.waitSynchronization(
        205, {orphanProcessHandle}, 0x10A8, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(orphanWaitRuntime.pendingWaitCount() == 1);
    assert(orphanWaitRuntime.closeHandle(orphanProcessHandle));
    assert(orphanWaitRuntime.processCount() == 1);
    assert(orphanWaitRuntime.handleCount() == 1);
    assert(orphanWaitRuntime.terminateProcessById(orphanProcessId));
    assert(orphanWaitRuntime.pendingWaitCount() == 0);
    assert(orphanWaitRuntime.queuedCompletionCount() == 1);
    auto orphanCompletion = orphanWaitRuntime.peekCompletion();
    assert(orphanCompletion && orphanCompletion->threadId == 205);
    assert(orphanWaitRuntime.acknowledgeCompletion(orphanCompletion->sequence));
    assert(orphanWaitRuntime.processCount() == 0);
    assert(orphanWaitRuntime.terminateThread(205));
    assert(orphanWaitRuntime.closeHandle(orphanWaiter));
    assert(orphanWaitRuntime.handleCount() == 0);

    // An exited process remains owned while a duplicate guest handle exists,
    // and is reclaimed exactly when the final alias closes.
    GuestProcessSyncRuntime aliasOwnerRuntime;
    GuestProcessSyncRuntime::Handle aliasOwnerA = 0, aliasOwnerB = 0;
    uint64_t aliasOwnerId = 0;
    assert(aliasOwnerRuntime.createProcessObject(aliasOwnerA, aliasOwnerId));
    assert(aliasOwnerRuntime.duplicateHandle(aliasOwnerA, aliasOwnerB));
    assert(aliasOwnerRuntime.startProcessById(aliasOwnerId));
    assert(aliasOwnerRuntime.closeHandle(aliasOwnerA));
    assert(aliasOwnerRuntime.processCount() == 1);
    assert(aliasOwnerRuntime.terminateProcessById(aliasOwnerId));
    assert(aliasOwnerRuntime.processCount() == 1);
    assert(aliasOwnerRuntime.handleTable().isValid(aliasOwnerB));
    assert(aliasOwnerRuntime.closeHandle(aliasOwnerB));
    assert(aliasOwnerRuntime.processCount() == 0);
    assert(aliasOwnerRuntime.handleCount() == 0);

    // Process shutdown retires all owned records, completes a multi-object
    // wait only once, and leaves open exited handles valid until closed.
    GuestProcessSyncRuntime allProcessRuntime;
    GuestProcessSyncRuntime::Handle allProcessWaiter = 0;
    GuestProcessSyncRuntime::Handle allProcessA = 0, allProcessB = 0;
    uint64_t allProcessIdA = 0, allProcessIdB = 0;
    assert(allProcessRuntime.registerThread(210, allProcessWaiter));
    assert(allProcessRuntime.createProcessObject(allProcessA, allProcessIdA));
    assert(allProcessRuntime.createProcessObject(allProcessB, allProcessIdB));
    assert(allProcessIdA != allProcessIdB);
    assert(allProcessRuntime.waitSynchronization(
        210, {allProcessA, allProcessB}, 0x10A0, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(allProcessRuntime.pendingWaitCount() == 1);
    allProcessRuntime.terminateAllProcesses();
    assert(allProcessRuntime.pendingWaitCount() == 0);
    assert(allProcessRuntime.queuedCompletionCount() == 1);
    auto allProcessCompletion = allProcessRuntime.peekCompletion();
    assert(allProcessCompletion && allProcessCompletion->threadId == 210);
    assert(allProcessRuntime.processStateForId(
        allProcessIdA, ownerState));
    assert(ownerState == GuestProcessSyncObject::State::Exited);
    assert(allProcessRuntime.processStateForId(
        allProcessIdB, ownerState));
    assert(ownerState == GuestProcessSyncObject::State::Exited);
    assert(allProcessRuntime.acknowledgeCompletion(allProcessCompletion->sequence));
    assert(allProcessRuntime.closeHandle(allProcessA));
    assert(allProcessRuntime.processCount() == 1);
    assert(allProcessRuntime.closeHandle(allProcessB));
    assert(allProcessRuntime.processCount() == 0);
    assert(allProcessRuntime.terminateThread(210));
    assert(allProcessRuntime.closeHandle(allProcessWaiter));
    assert(allProcessRuntime.handleCount() == 0);

    // A process owns its registered threads. Exiting one process discards
    // its child wait, wakes external observers of its thread handles, and leaves
    // threads belonging to another process untouched.
    GuestProcessSyncRuntime processThreadRuntime;
    GuestProcessSyncRuntime::Handle processAHandle = 0, processBHandle = 0;
    GuestProcessSyncRuntime::Handle processAThread = 0, processBThread = 0;
    GuestProcessSyncRuntime::Handle externalObserver = 0, processThreadEvent = 0;
    uint64_t processAId = 0, processBId = 0;
    assert(processThreadRuntime.createProcessObject(processAHandle, processAId));
    assert(processThreadRuntime.createProcessObject(processBHandle, processBId));
    assert(processThreadRuntime.registerProcessThread(processAId, 220, processAThread));
    assert(processThreadRuntime.registerProcessThread(processBId, 222, processBThread));
    assert(processThreadRuntime.registerThread(221, externalObserver));
    assert(processThreadRuntime.createEvent(processThreadEvent));
    uint64_t childOwnerId = 0;
    assert(processThreadRuntime.processIdForThread(220, childOwnerId));
    assert(childOwnerId == processAId);
    assert(processThreadRuntime.processThreadCount(processAId) == 1);
    assert(processThreadRuntime.processThreadCount(processBId) == 1);

    // The child itself is waiting on an unrelated event; an external observer
    // is waiting for the child thread's exit signal.
    assert(processThreadRuntime.waitSynchronization(
        220, {processThreadEvent}, 0x10B0, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(processThreadRuntime.waitSynchronization(
        221, {processAThread}, 0x10B4, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(processThreadRuntime.pendingWaitCount() == 2);

    assert(processThreadRuntime.terminateProcessById(processAId));
    assert(processThreadRuntime.pendingWaitCount() == 0);
    assert(processThreadRuntime.queuedCompletionCount() == 1);
    auto childExitCompletion = processThreadRuntime.peekCompletion();
    assert(childExitCompletion && childExitCompletion->threadId == 221);
    assert(childExitCompletion->resultCode ==
           static_cast<uint32_t>(SvcResult::Success));
    assert(processThreadRuntime.acknowledgeCompletion(childExitCompletion->sequence));
    assert(!processThreadRuntime.canTerminateThread(220));
    assert(processThreadRuntime.handleTable().isValid(processAThread));
    std::shared_ptr<GuestThreadSyncObject> processAThreadObject;
    assert(processThreadRuntime.handleTable().getThread(
        processAThread, processAThreadObject) ==
        GuestProcessHandleTable::Result::Success);
    assert(processAThreadObject->isSignaled());
    assert(!processThreadRuntime.processIdForThread(220, childOwnerId));
    assert(childOwnerId == 0);
    assert(processThreadRuntime.processThreadCount(processAId) == 0);
    assert(processThreadRuntime.processThreadCount(processBId) == 1);
    assert(processThreadRuntime.canTerminateThread(222));
    assert(!processThreadRuntime.terminateProcessById(processAId));
    // Closing every child handle does not drop the process-owned live thread;
    // the process manager can still terminate and reclaim it by process ID.
    assert(processThreadRuntime.closeHandle(processBThread));
    assert(processThreadRuntime.canTerminateThread(222));
    GuestProcessSyncRuntime::Handle rejectedChildHandle = 0xFFFFFFFFu;
    assert(!processThreadRuntime.registerProcessThread(
        processAId, 223, rejectedChildHandle));
    assert(rejectedChildHandle == 0);

    // A never-started child can be discarded without leaving a stale PID->TID
    // ownership edge that would block process reclamation.
    GuestProcessSyncRuntime::Handle unstartedChild = 0;
    assert(processThreadRuntime.registerProcessThread(
        processBId, 224, unstartedChild));
    assert(processThreadRuntime.processThreadCount(processBId) == 2);
    assert(processThreadRuntime.discardUnstartedThread(224, unstartedChild));
    assert(processThreadRuntime.processThreadCount(processBId) == 1);
    assert(!processThreadRuntime.processIdForThread(224, childOwnerId));

    assert(processThreadRuntime.closeHandle(processAThread));
    assert(processThreadRuntime.closeHandle(processAHandle));
    assert(processThreadRuntime.processCount() == 1);
    assert(processThreadRuntime.terminateProcessById(processBId));
    assert(!processThreadRuntime.canTerminateThread(222));
    assert(!processThreadRuntime.handleTable().isValid(processBThread));
    assert(processThreadRuntime.closeHandle(processBHandle));
    assert(processThreadRuntime.processCount() == 0);
    assert(processThreadRuntime.terminateThread(221));
    assert(processThreadRuntime.closeHandle(externalObserver));
    assert(processThreadRuntime.closeHandle(processThreadEvent));
    assert(processThreadRuntime.handleCount() == 0);
    assert(processThreadRuntime.pendingWaitCount() == 0);
    assert(processThreadRuntime.queuedCompletionCount() == 0);

    // Force failure after the process->thread ownership edge is installed.
    // Registration must roll back both indexes, the just-created handle and
    // the live-thread object, then allow the same TID to be registered again.
    GuestProcessSyncRuntime ownershipRollbackRuntime;
    GuestProcessSyncRuntime::Handle rollbackProcessHandle = 0;
    uint64_t rollbackProcessId = 0;
    assert(ownershipRollbackRuntime.createProcessObject(
        rollbackProcessHandle, rollbackProcessId));
    ownershipRollbackRuntime
        .failNextProcessThreadRegistrationAfterOwnerSetForTesting();
    GuestProcessSyncRuntime::Handle rolledBackChildHandle = 0xFFFFFFFFu;
    assert(!ownershipRollbackRuntime.registerProcessThread(
        rollbackProcessId, 230, rolledBackChildHandle));
    assert(rolledBackChildHandle == 0);
    assert(ownershipRollbackRuntime.handleCount() == 1);
    assert(ownershipRollbackRuntime.processCount() == 1);
    assert(ownershipRollbackRuntime.processThreadCount(rollbackProcessId) == 0);
    uint64_t rolledBackOwnerId = 0xFFFFFFFFu;
    assert(!ownershipRollbackRuntime.processIdForThread(230, rolledBackOwnerId));
    assert(rolledBackOwnerId == 0);
    GuestProcessSyncRuntime::Handle staleRolledBackThreadHandle = 0xFFFFFFFFu;
    assert(!ownershipRollbackRuntime.threadHandle(
        230, staleRolledBackThreadHandle));
    assert(ownershipRollbackRuntime.registerProcessThread(
        rollbackProcessId, 230, rolledBackChildHandle));
    assert(rolledBackChildHandle != 0);
    assert(ownershipRollbackRuntime.processThreadCount(rollbackProcessId) == 1);
    assert(ownershipRollbackRuntime.terminateProcessById(rollbackProcessId));
    assert(ownershipRollbackRuntime.processThreadCount(rollbackProcessId) == 0);
    assert(ownershipRollbackRuntime.closeHandle(rolledBackChildHandle));
    assert(ownershipRollbackRuntime.closeHandle(rollbackProcessHandle));
    assert(ownershipRollbackRuntime.processCount() == 0);
    assert(ownershipRollbackRuntime.handleCount() == 0);

    // A full guest handle table must not leave an owner-only process record
    // behind when createProcessObject cannot publish its process handle.
    GuestProcessSyncRuntime processHandleCapacityRuntime;
    std::vector<GuestProcessSyncRuntime::Handle> capacityHandles;
    capacityHandles.reserve(GuestProcessHandleTable::MaxTableSize);
    for (size_t i = 0; i < GuestProcessHandleTable::MaxTableSize; ++i) {
        GuestProcessSyncRuntime::Handle handle = 0;
        assert(processHandleCapacityRuntime.createEvent(handle));
        capacityHandles.push_back(handle);
    }
    assert(processHandleCapacityRuntime.handleCount() ==
           GuestProcessHandleTable::MaxTableSize);
    GuestProcessSyncRuntime::Handle rejectedProcessHandle = 0xFFFFFFFFu;
    uint64_t rejectedProcessId = 0xFFFFFFFFu;
    assert(!processHandleCapacityRuntime.createProcessObject(
        rejectedProcessHandle, rejectedProcessId));
    assert(rejectedProcessHandle == 0 && rejectedProcessId == 0);
    assert(processHandleCapacityRuntime.processCount() == 0);
    assert(processHandleCapacityRuntime.handleCount() ==
           GuestProcessHandleTable::MaxTableSize);
    assert(processHandleCapacityRuntime.closeHandle(capacityHandles.back()));
    capacityHandles.pop_back();
    assert(processHandleCapacityRuntime.createProcessObject(
        rejectedProcessHandle, rejectedProcessId));
    assert(rejectedProcessHandle != 0 && rejectedProcessId != 0);
    assert(processHandleCapacityRuntime.processCount() == 1);
    assert(processHandleCapacityRuntime.closeHandle(rejectedProcessHandle));
    assert(processHandleCapacityRuntime.processCount() == 1);
    // This process remains Created and manager-owned after its last handle
    // closes; terminate it explicitly to prove the table recovers cleanly.
    assert(processHandleCapacityRuntime.terminateProcessById(rejectedProcessId));
    assert(processHandleCapacityRuntime.processCount() == 0);
    for (const auto handle : capacityHandles)
        assert(processHandleCapacityRuntime.closeHandle(handle));
    assert(processHandleCapacityRuntime.handleCount() == 0);

    // A process exit must invalidate child completions that were already
    // published but not yet consumed, while still waking external observers
    // waiting on those child threads. Sequence numbers remain monotonic even
    // though the two child completions are removed from the queue.
    GuestProcessSyncRuntime queuedChildExitRuntime;
    GuestProcessSyncRuntime::Handle queuedChildProcess = 0;
    GuestProcessSyncRuntime::Handle queuedChildA = 0, queuedChildB = 0;
    GuestProcessSyncRuntime::Handle queuedObserverA = 0, queuedObserverB = 0;
    GuestProcessSyncRuntime::Handle queuedWriteA = 0, queuedReadA = 0;
    GuestProcessSyncRuntime::Handle queuedWriteB = 0, queuedReadB = 0;
    uint64_t queuedProcessId = 0;
    assert(queuedChildExitRuntime.createProcessObject(
        queuedChildProcess, queuedProcessId));
    assert(queuedChildExitRuntime.registerProcessThread(
        queuedProcessId, 810, queuedChildA));
    assert(queuedChildExitRuntime.registerProcessThread(
        queuedProcessId, 811, queuedChildB));
    assert(queuedChildExitRuntime.registerThread(812, queuedObserverA));
    assert(queuedChildExitRuntime.registerThread(813, queuedObserverB));
    assert(queuedChildExitRuntime.createEventPair(queuedWriteA, queuedReadA) ==
           GuestProcessHandleTable::Result::Success);
    assert(queuedChildExitRuntime.createEventPair(queuedWriteB, queuedReadB) ==
           GuestProcessHandleTable::Result::Success);

    assert(queuedChildExitRuntime.waitSynchronization(
        810, {queuedReadA}, 0x4010, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(queuedChildExitRuntime.waitSynchronization(
        811, {queuedReadB}, 0x4014, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(queuedChildExitRuntime.waitSynchronization(
        812, {queuedChildA}, 0x4018, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(queuedChildExitRuntime.waitSynchronization(
        813, {queuedChildB}, 0x401C, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);

    // Publish both child completions, but deliberately leave them unacknowledged.
    assert(queuedChildExitRuntime.signalEvent(queuedWriteA) == SvcResult::Success);
    assert(queuedChildExitRuntime.signalEvent(queuedWriteB) == SvcResult::Success);
    assert(queuedChildExitRuntime.pendingWaitCount() == 2);
    assert(queuedChildExitRuntime.queuedCompletionCount() == 2);
    auto queuedChildCompletionA = queuedChildExitRuntime.peekCompletion();
    assert(queuedChildCompletionA && queuedChildCompletionA->threadId == 810);
    assert(queuedChildCompletionA->sequence == 1);
    // Consume the first item, leaving an acknowledged prefix before the
    // second child completion. Process exit must filter only the active suffix.
    assert(queuedChildExitRuntime.acknowledgeCompletion(queuedChildCompletionA->sequence));
    assert(queuedChildExitRuntime.completionHeadForTesting() == 1);
    assert(queuedChildExitRuntime.queuedCompletionCount() == 1);

    assert(queuedChildExitRuntime.terminateProcessById(queuedProcessId));
    assert(queuedChildExitRuntime.pendingWaitCount() == 0);
    assert(queuedChildExitRuntime.queuedCompletionCount() == 2);
    bool sawObserverA = false;
    bool sawObserverB = false;
    for (size_t i = 0; i < 2; ++i) {
        const auto completion = queuedChildExitRuntime.peekCompletion();
        assert(completion);
        assert(completion->threadId == 812 || completion->threadId == 813);
        assert(completion->sequence >= 3);
        if (completion->threadId == 812) {
            assert(!sawObserverA);
            sawObserverA = true;
        } else {
            assert(!sawObserverB);
            sawObserverB = true;
        }
        assert(queuedChildExitRuntime.acknowledgeCompletion(completion->sequence));
    }
    assert(sawObserverA && sawObserverB);
    assert(queuedChildExitRuntime.queuedCompletionCount() == 0);
    assert(queuedChildExitRuntime.processThreadCount(queuedProcessId) == 0);
    assert(queuedChildExitRuntime.closeHandle(queuedChildA));
    assert(queuedChildExitRuntime.closeHandle(queuedChildB));
    assert(queuedChildExitRuntime.closeHandle(queuedObserverA));
    assert(queuedChildExitRuntime.closeHandle(queuedObserverB));
    assert(queuedChildExitRuntime.closeHandle(queuedWriteA));
    assert(queuedChildExitRuntime.closeHandle(queuedReadA));
    assert(queuedChildExitRuntime.closeHandle(queuedWriteB));
    assert(queuedChildExitRuntime.closeHandle(queuedReadB));
    assert(queuedChildExitRuntime.closeHandle(queuedChildProcess));
    assert(queuedChildExitRuntime.processCount() == 0);
    assert(queuedChildExitRuntime.handleCount() == 0);

    // Process IDs remain monotonic across owner reclamation and runtime reset;
    // an old PID cannot accidentally resolve to a newly-created process.
    GuestProcessSyncRuntime pidGenerationRuntime;
    GuestProcessSyncRuntime::Handle oldPidHandle = 0, newPidHandle = 0;
    uint64_t oldPid = 0, newPid = 0;
    assert(pidGenerationRuntime.createProcessObject(oldPidHandle, oldPid));
    pidGenerationRuntime.reset();
    assert(pidGenerationRuntime.createProcessObject(newPidHandle, newPid));
    assert(newPid > oldPid);
    assert(!pidGenerationRuntime.openProcessHandle(oldPid, staleProcessHandle));
    assert(staleProcessHandle == 0);
    assert(pidGenerationRuntime.processCount() == 1);
    assert(pidGenerationRuntime.terminateProcess(newPidHandle));
    assert(pidGenerationRuntime.closeHandle(newPidHandle));
    assert(pidGenerationRuntime.processCount() == 0);

    // Repeated process creation, PID lookup, handle duplication and exit must
    // not leak the process owner map or handle slots.
    GuestProcessSyncRuntime processStressRuntime;
    uint64_t previousProcessId = 0;
    for (uint32_t i = 0; i < 2048; ++i) {
        GuestProcessSyncRuntime::Handle primary = 0, alias = 0;
        uint64_t currentProcessId = 0;
        assert(processStressRuntime.createProcessObject(primary, currentProcessId));
        assert(currentProcessId > previousProcessId);
        previousProcessId = currentProcessId;
        assert(processStressRuntime.duplicateHandle(primary, alias));
        assert(processStressRuntime.closeHandle(primary));
        assert(processStressRuntime.startProcessById(currentProcessId));
        assert(processStressRuntime.terminateProcessById(currentProcessId));
        assert(processStressRuntime.processCount() == 1);
        assert(processStressRuntime.closeHandle(alias));
        assert(processStressRuntime.processCount() == 0);
        assert(processStressRuntime.handleCount() == 0);
        GuestProcessSyncRuntime::Handle staleAlias = 0xFFFFFFFFu;
        assert(!processStressRuntime.openProcessHandle(currentProcessId, staleAlias));
        assert(staleAlias == 0);
    }


    // Object identifiers are never reused after UINT64_MAX. Existing objects
    // remain usable, but every new object-producing operation fails closed.
    GuestProcessSyncRuntime objectIdRuntime;
    const uint64_t maximumObjectId = std::numeric_limits<uint64_t>::max();
    assert(objectIdRuntime.setNextObjectIdForTesting(maximumObjectId - 1));
    GuestProcessSyncRuntime::Handle objectIdWrite = 0, objectIdRead = 0;
    assert(objectIdRuntime.createEventPair(objectIdWrite, objectIdRead) ==
           GuestProcessHandleTable::Result::Success);
    GuestProcessSyncRuntime::Handle objectIdThread = 0;
    assert(objectIdRuntime.registerThread(590, objectIdThread));
    assert(objectIdRuntime.nextObjectIdForTesting() == 0);
    assert(!objectIdRuntime.setNextObjectIdForTesting(1));

    GuestProcessSyncRuntime::Handle exhaustedEvent = 0xFFFFFFFFu;
    assert(!objectIdRuntime.createEvent(exhaustedEvent));
    assert(exhaustedEvent == 0);
    GuestProcessSyncRuntime::Handle exhaustedWrite = 0xFFFFFFFFu;
    GuestProcessSyncRuntime::Handle exhaustedRead = 0xFFFFFFFFu;
    assert(objectIdRuntime.createEventPair(exhaustedWrite, exhaustedRead) ==
           GuestProcessHandleTable::Result::OutOfResource);
    assert(exhaustedWrite == 0 && exhaustedRead == 0);
    assert(!objectIdRuntime.createProcessRecordWithId(990));
    uint64_t exhaustedProcessId = 99;
    assert(!objectIdRuntime.createProcessRecord(exhaustedProcessId));
    assert(exhaustedProcessId == 0);
    assert(objectIdRuntime.processCount() == 0);

    assert(objectIdRuntime.signalEvent(objectIdWrite) == SvcResult::Success);
    const auto existingObjectWait = objectIdRuntime.waitSynchronization(
        590, {objectIdRead}, 0x1FF0, -1);
    assert(existingObjectWait.disposition ==
           GuestProcessSyncRuntime::WaitDisposition::Completed);
    assert(existingObjectWait.result == SvcResult::Success);
    assert(existingObjectWait.index == 0);
    objectIdRuntime.reset();
    assert(objectIdRuntime.nextObjectIdForTesting() == 0);
    assert(objectIdRuntime.handleCount() == 0);
    // Reset must not revive an exhausted identity space.
    GuestProcessSyncRuntime::Handle exhaustedAfterReset = 0xFFFFFFFFu;
    assert(!objectIdRuntime.createEvent(exhaustedAfterReset));
    assert(exhaustedAfterReset == 0);
    assert(objectIdRuntime.createEventPair(
        exhaustedWrite, exhaustedRead) ==
        GuestProcessHandleTable::Result::OutOfResource);
    assert(exhaustedWrite == 0 && exhaustedRead == 0);

    // A shared_ptr obtained from the low-level handle table can outlive reset.
    // Reusing its object ID would collide in objectWaiters_: signaling a new
    // event could incorrectly complete a wait on this unsignaled old object.
    GuestProcessSyncRuntime resetIdentityRuntime;
    GuestProcessSyncRuntime::Handle oldIdentityWrite = 0, oldIdentityRead = 0;
    assert(resetIdentityRuntime.createEventPair(
        oldIdentityWrite, oldIdentityRead) ==
        GuestProcessHandleTable::Result::Success);
    std::shared_ptr<GuestSyncObject> retainedOldReadable;
    assert(resetIdentityRuntime.handleTable().get(
        oldIdentityRead, retainedOldReadable) ==
        GuestProcessHandleTable::Result::Success);
    const uint64_t retainedOldObjectId = retainedOldReadable->objectId();
    resetIdentityRuntime.reset();
    assert(resetIdentityRuntime.nextObjectIdForTesting() > retainedOldObjectId);

    GuestProcessSyncRuntime::Handle identityWaiter = 0;
    GuestProcessSyncRuntime::Handle newIdentityWrite = 0, newIdentityRead = 0;
    assert(resetIdentityRuntime.registerThread(595, identityWaiter));
    assert(resetIdentityRuntime.createEventPair(
        newIdentityWrite, newIdentityRead) ==
        GuestProcessHandleTable::Result::Success);
    std::shared_ptr<GuestSyncObject> newIdentityWriter;
    assert(resetIdentityRuntime.handleTable().get(
        newIdentityWrite, newIdentityWriter) ==
        GuestProcessHandleTable::Result::Success);
    assert(newIdentityWriter->objectId() != retainedOldObjectId);

    GuestProcessSyncRuntime::Handle retainedOldHandle = 0;
    assert(resetIdentityRuntime.handleTable().insert(
        retainedOldReadable, retainedOldHandle) ==
        GuestProcessHandleTable::Result::Success);
    assert(!retainedOldReadable->isSignaled());
    const auto retainedOldWait = resetIdentityRuntime.waitSynchronization(
        595, {retainedOldHandle}, 0x1FF4, -1);
    assert(retainedOldWait.disposition ==
           GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(resetIdentityRuntime.signalEvent(newIdentityWrite) == SvcResult::Success);
    // The new event has a different object ID; it must not wake the stale object.
    assert(resetIdentityRuntime.pendingWaitCount() == 1);
    assert(resetIdentityRuntime.queuedCompletionCount() == 0);
    assert(!retainedOldReadable->isSignaled());
    assert(resetIdentityRuntime.terminateThread(595));
    assert(resetIdentityRuntime.pendingWaitCount() == 0);
    for (const auto handle : {identityWaiter, newIdentityWrite,
                              newIdentityRead, retainedOldHandle})
        assert(resetIdentityRuntime.closeHandle(handle));
    assert(resetIdentityRuntime.handleCount() == 0);

    // Different runtime instances may have the same numeric object ID. The
    // destination runtime must not route a source-runtime object's wait when
    // its own same-ID event is signaled; routing is by shared signal-state identity.
    GuestProcessSyncRuntime sourceObjectRuntime, destinationObjectRuntime;
    GuestProcessSyncRuntime::Handle sourceWrite = 0, sourceRead = 0;
    GuestProcessSyncRuntime::Handle destinationWrite = 0, destinationRead = 0;
    assert(sourceObjectRuntime.createEventPair(sourceWrite, sourceRead) ==
           GuestProcessHandleTable::Result::Success);
    assert(destinationObjectRuntime.createEventPair(
        destinationWrite, destinationRead) ==
        GuestProcessHandleTable::Result::Success);
    std::shared_ptr<GuestSyncObject> sourceReadableObject;
    std::shared_ptr<GuestSyncObject> destinationWritableObject;
    assert(sourceObjectRuntime.handleTable().get(
        sourceRead, sourceReadableObject) ==
        GuestProcessHandleTable::Result::Success);
    assert(destinationObjectRuntime.handleTable().get(
        destinationWrite, destinationWritableObject) ==
        GuestProcessHandleTable::Result::Success);
    assert(sourceReadableObject->objectId() ==
           destinationWritableObject->objectId());
    GuestProcessSyncRuntime::Handle destinationWaiter = 0;
    assert(destinationObjectRuntime.registerThread(596, destinationWaiter));
    GuestProcessSyncRuntime::Handle foreignObjectHandle = 0;
    assert(destinationObjectRuntime.handleTable().insert(
        sourceReadableObject, foreignObjectHandle) ==
        GuestProcessHandleTable::Result::Success);
    assert(destinationObjectRuntime.waitSynchronization(
        596, {foreignObjectHandle}, 0x1FF8, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(destinationObjectRuntime.signalEvent(destinationWrite) ==
           SvcResult::Success);
    assert(destinationObjectRuntime.pendingWaitCount() == 1);
    assert(destinationObjectRuntime.queuedCompletionCount() == 0);
    assert(!sourceReadableObject->isSignaled());
    assert(destinationObjectRuntime.terminateThread(596));
    for (const auto handle : {destinationWaiter, destinationWrite,
                              destinationRead, foreignObjectHandle})
        assert(destinationObjectRuntime.closeHandle(handle));
    for (const auto handle : {sourceWrite, sourceRead})
        assert(sourceObjectRuntime.closeHandle(handle));
    assert(destinationObjectRuntime.handleCount() == 0);
    assert(sourceObjectRuntime.handleCount() == 0);

    // Defensive low-level objects may have no signal-state allocation. They
    // still need distinct waiter identities instead of sharing a null key.
    GuestProcessSyncRuntime nullSignalIdentityRuntime;
    auto nullSignalReadable = std::make_shared<GuestSyncObject>(
        12001, GuestSyncObjectType::Event,
        std::shared_ptr<GuestSignalState>{}, false);
    auto nullSignalWritable = std::make_shared<GuestSyncObject>(
        12001, GuestSyncObjectType::Event,
        std::shared_ptr<GuestSignalState>{}, true);
    GuestProcessSyncRuntime::Handle nullSignalReadHandle = 0;
    GuestProcessSyncRuntime::Handle nullSignalWriteHandle = 0;
    GuestProcessSyncRuntime::Handle nullSignalWaiter = 0;
    assert(nullSignalIdentityRuntime.handleTable().insert(
        nullSignalReadable, nullSignalReadHandle) ==
        GuestProcessHandleTable::Result::Success);
    assert(nullSignalIdentityRuntime.handleTable().insert(
        nullSignalWritable, nullSignalWriteHandle) ==
        GuestProcessHandleTable::Result::Success);
    assert(nullSignalIdentityRuntime.registerThread(597, nullSignalWaiter));
    assert(nullSignalIdentityRuntime.waitSynchronization(
        597, {nullSignalReadHandle}, 0x1FFC, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(nullSignalIdentityRuntime.signalEvent(nullSignalWriteHandle) ==
           SvcResult::Success);
    assert(nullSignalIdentityRuntime.pendingWaitCount() == 1);
    assert(nullSignalIdentityRuntime.queuedCompletionCount() == 0);
    assert(nullSignalIdentityRuntime.terminateThread(597));
    for (const auto handle : {nullSignalReadHandle, nullSignalWriteHandle,
                              nullSignalWaiter})
        assert(nullSignalIdentityRuntime.closeHandle(handle));
    assert(nullSignalIdentityRuntime.handleCount() == 0);

    // Phase 1.37: completion sequence exhaustion is fail-closed for new
    // blocking waits, but it must not break already-signaled or immediate waits.
    GuestProcessSyncRuntime sequenceRuntime;
    GuestProcessSyncRuntime::Handle sequenceThreadA = 0, sequenceThreadB = 0;
    GuestProcessSyncRuntime::Handle sequenceThreadC = 0;
    GuestProcessSyncRuntime::Handle sequenceWrite = 0, sequenceRead = 0;
    assert(sequenceRuntime.registerThread(600, sequenceThreadA));
    assert(sequenceRuntime.registerThread(601, sequenceThreadB));
    assert(sequenceRuntime.registerThread(602, sequenceThreadC));
    assert(sequenceRuntime.createEventPair(sequenceWrite, sequenceRead) ==
           GuestProcessHandleTable::Result::Success);
    const uint64_t maximumSequence = std::numeric_limits<uint64_t>::max();
    assert(sequenceRuntime.setNextCompletionSequenceForTesting(maximumSequence - 1));

    auto sequenceWaitA = sequenceRuntime.waitSynchronization(
        600, {sequenceRead}, 0x2000, -1);
    auto sequenceWaitB = sequenceRuntime.waitSynchronization(
        601, {sequenceRead}, 0x2004, -1);
    assert(sequenceWaitA.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(sequenceWaitB.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
    const auto exhaustedReservation = sequenceRuntime.waitSynchronization(
        602, {sequenceRead}, 0x2008, -1);
    assert(exhaustedReservation.disposition ==
           GuestProcessSyncRuntime::WaitDisposition::ResourceFailure);
    assert(exhaustedReservation.result == SvcResult::OutOfResource);
    assert(!exhaustedReservation.writeIndex);
    assert(sequenceRuntime.pendingWaitCount() == 2);
    assert(sequenceRuntime.waiterLinkCountForTesting(sequenceRead) == 2);

    assert(sequenceRuntime.signalEvent(sequenceWrite) == SvcResult::Success);
    auto sequenceCompletionA = sequenceRuntime.peekCompletion();
    assert(sequenceCompletionA && sequenceCompletionA->threadId == 600);
    assert(sequenceCompletionA->sequence == maximumSequence - 1);
    assert(sequenceRuntime.acknowledgeCompletion(sequenceCompletionA->sequence));
    auto sequenceCompletionB = sequenceRuntime.peekCompletion();
    assert(sequenceCompletionB && sequenceCompletionB->threadId == 601);
    assert(sequenceCompletionB->sequence == maximumSequence);
    assert(sequenceRuntime.acknowledgeCompletion(sequenceCompletionB->sequence));
    assert(sequenceRuntime.nextCompletionSequenceForTesting() == 0);
    assert(!sequenceRuntime.setNextCompletionSequenceForTesting(1));

    // Immediate success takes precedence over exhausted completion IDs.
    const auto immediateAfterExhaustion = sequenceRuntime.waitSynchronization(
        602, {sequenceRead}, 0x2008, -1);
    assert(immediateAfterExhaustion.disposition ==
           GuestProcessSyncRuntime::WaitDisposition::Completed);
    assert(immediateAfterExhaustion.result == SvcResult::Success);
    assert(immediateAfterExhaustion.index == 0);
    assert(sequenceRuntime.clearEvent(sequenceWrite) == SvcResult::Success);

    // An unsignaled zero-timeout wait is also immediate and consumes no ID.
    const auto zeroTimeoutAfterExhaustion = sequenceRuntime.waitSynchronization(
        602, {sequenceRead}, 0x2008, 0);
    assert(zeroTimeoutAfterExhaustion.disposition ==
           GuestProcessSyncRuntime::WaitDisposition::Completed);
    assert(zeroTimeoutAfterExhaustion.result == SvcResult::TimedOut);
    assert(!zeroTimeoutAfterExhaustion.writeIndex);

    // Once no sequence remains, another blocking wait is rejected without
    // publishing a waiter backlink or consuming additional storage.
    const auto blockedAfterExhaustion = sequenceRuntime.waitSynchronization(
        602, {sequenceRead}, 0x2008, -1);
    assert(blockedAfterExhaustion.disposition ==
           GuestProcessSyncRuntime::WaitDisposition::ResourceFailure);
    assert(sequenceRuntime.pendingWaitCount() == 0);
    assert(sequenceRuntime.waiterLinkCountForTesting(sequenceRead) == 0);

    // Reset clears outstanding work but cannot rewind exhausted completion IDs.
    sequenceRuntime.reset();
    assert(sequenceRuntime.nextCompletionSequenceForTesting() == 0);
    assert(sequenceRuntime.queuedCompletionCount() == 0);
    assert(sequenceRuntime.pendingWaitCount() == 0);
    GuestProcessSyncRuntime::Handle resetThread = 0, resetWrite = 0, resetRead = 0;
    assert(sequenceRuntime.registerThread(603, resetThread));
    assert(sequenceRuntime.createEventPair(resetWrite, resetRead) ==
           GuestProcessHandleTable::Result::Success);
    const auto resetAfterExhaustion = sequenceRuntime.waitSynchronization(
        603, {resetRead}, 0x2010, -1);
    assert(resetAfterExhaustion.disposition ==
           GuestProcessSyncRuntime::WaitDisposition::ResourceFailure);
    assert(resetAfterExhaustion.result == SvcResult::OutOfResource);
    assert(sequenceRuntime.pendingWaitCount() == 0);
    assert(sequenceRuntime.waiterLinkCountForTesting(resetRead) == 0);
    assert(sequenceRuntime.closeHandle(resetThread));
    assert(sequenceRuntime.closeHandle(resetWrite));
    assert(sequenceRuntime.closeHandle(resetRead));

    // A completion copied before reset must not acknowledge a later-session
    // completion even when both waits use the same thread ID and object slots.
    GuestProcessSyncRuntime staleAckRuntime;
    GuestProcessSyncRuntime::Handle staleAckThread = 0;
    GuestProcessSyncRuntime::Handle staleAckWrite = 0, staleAckRead = 0;
    assert(staleAckRuntime.registerThread(604, staleAckThread));
    assert(staleAckRuntime.createEventPair(staleAckWrite, staleAckRead) ==
           GuestProcessHandleTable::Result::Success);
    assert(staleAckRuntime.waitSynchronization(
        604, {staleAckRead}, 0x2014, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(staleAckRuntime.signalEvent(staleAckWrite) == SvcResult::Success);
    const auto copiedBeforeReset = staleAckRuntime.peekCompletion();
    assert(copiedBeforeReset && copiedBeforeReset->sequence == 1);
    staleAckRuntime.reset();
    assert(staleAckRuntime.queuedCompletionCount() == 0);
    assert(staleAckRuntime.nextCompletionSequenceForTesting() == 2);

    GuestProcessSyncRuntime::Handle nextSessionThread = 0;
    GuestProcessSyncRuntime::Handle nextSessionWrite = 0, nextSessionRead = 0;
    assert(staleAckRuntime.registerThread(604, nextSessionThread));
    assert(staleAckRuntime.createEventPair(nextSessionWrite, nextSessionRead) ==
           GuestProcessHandleTable::Result::Success);
    assert(staleAckRuntime.waitSynchronization(
        604, {nextSessionRead}, 0x2018, -1).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(staleAckRuntime.signalEvent(nextSessionWrite) == SvcResult::Success);
    const auto currentSessionCompletion = staleAckRuntime.peekCompletion();
    assert(currentSessionCompletion && currentSessionCompletion->sequence == 2);
    assert(currentSessionCompletion->threadId == 604);
    assert(!staleAckRuntime.acknowledgeCompletion(copiedBeforeReset->sequence));
    const auto stillQueued = staleAckRuntime.peekCompletion();
    assert(stillQueued && stillQueued->sequence == 2);
    assert(staleAckRuntime.acknowledgeCompletion(currentSessionCompletion->sequence));
    assert(staleAckRuntime.queuedCompletionCount() == 0);
    for (const auto handle : {nextSessionThread, nextSessionWrite, nextSessionRead})
        assert(staleAckRuntime.closeHandle(handle));

    // Completion numbering follows publication order, not wait registration
    // order. This exercises independent guest waiters completed out of order.
    GuestProcessSyncRuntime outOfOrderRuntime;
    GuestProcessSyncRuntime::Handle outOfOrderA = 0, outOfOrderB = 0;
    GuestProcessSyncRuntime::Handle writeA = 0, readA = 0, writeB = 0, readB = 0;
    assert(outOfOrderRuntime.registerThread(700, outOfOrderA));
    assert(outOfOrderRuntime.registerThread(701, outOfOrderB));
    assert(outOfOrderRuntime.createEventPair(writeA, readA) ==
           GuestProcessHandleTable::Result::Success);
    assert(outOfOrderRuntime.createEventPair(writeB, readB) ==
           GuestProcessHandleTable::Result::Success);
    assert(outOfOrderRuntime.waitSynchronization(700, {readA}, 0x2020, -1).disposition ==
           GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(outOfOrderRuntime.waitSynchronization(701, {readB}, 0x2024, -1).disposition ==
           GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(outOfOrderRuntime.signalEvent(writeB) == SvcResult::Success);
    auto outOfOrderFirst = outOfOrderRuntime.peekCompletion();
    assert(outOfOrderFirst && outOfOrderFirst->threadId == 701);
    assert(outOfOrderFirst->sequence == 1);
    assert(outOfOrderRuntime.acknowledgeCompletion(outOfOrderFirst->sequence));
    assert(outOfOrderRuntime.signalEvent(writeA) == SvcResult::Success);
    auto outOfOrderSecond = outOfOrderRuntime.peekCompletion();
    assert(outOfOrderSecond && outOfOrderSecond->threadId == 700);
    assert(outOfOrderSecond->sequence == 2);
    assert(outOfOrderRuntime.acknowledgeCompletion(outOfOrderSecond->sequence));
    for (const auto handle : {outOfOrderA, outOfOrderB, writeA, readA, writeB, readB})
        assert(outOfOrderRuntime.closeHandle(handle));

    // Bounded multi-wait stress: many guest threads wait on one shared event.
    // Calls into one GuestProcessSyncRuntime remain serialized by the owning
    // executor contract; the independent guest waiters still contend for one
    // completion source and exercise backlink removal and sequence ordering.
    GuestProcessSyncRuntime waiterStressRuntime;
    GuestProcessSyncRuntime::Handle stressWrite = 0, stressRead = 0;
    assert(waiterStressRuntime.createEventPair(stressWrite, stressRead) ==
           GuestProcessHandleTable::Result::Success);
    constexpr uint64_t StressWaiterBase = 1000;
    constexpr size_t StressWaiterCount = 128;
    std::array<GuestProcessSyncRuntime::Handle, StressWaiterCount> stressHandles{};
    for (size_t i = 0; i < StressWaiterCount; ++i) {
        const uint64_t threadId = StressWaiterBase + i;
        assert(waiterStressRuntime.registerThread(threadId, stressHandles[i]));
        const auto stressWait = waiterStressRuntime.waitSynchronization(
            threadId, {stressRead}, 0x3000 + i * sizeof(uint32_t), -1);
        assert(stressWait.disposition == GuestProcessSyncRuntime::WaitDisposition::Blocked);
        assert(waiterStressRuntime.pendingWaitCount() == i + 1);
        assert(waiterStressRuntime.completionCapacityForTesting() >= i + 1);
    }
    assert(waiterStressRuntime.signalEvent(stressWrite) == SvcResult::Success);
    assert(waiterStressRuntime.pendingWaitCount() == 0);
    assert(waiterStressRuntime.queuedCompletionCount() == StressWaiterCount);
    assert(waiterStressRuntime.waiterLinkCountForTesting(stressRead) == 0);
    for (size_t i = 0; i < StressWaiterCount; ++i) {
        const auto completion = waiterStressRuntime.peekCompletion();
        assert(completion);
        assert(completion->threadId == StressWaiterBase + i);
        assert(completion->sequence == i + 1);
        assert(completion->index == 0);
        assert(waiterStressRuntime.acknowledgeCompletion(completion->sequence));
    }
    for (const auto handle : stressHandles)
        assert(waiterStressRuntime.closeHandle(handle));
    assert(waiterStressRuntime.closeHandle(stressWrite));
    assert(waiterStressRuntime.closeHandle(stressRead));
    assert(waiterStressRuntime.handleCount() == 0);


    // Phase 1.50: acknowledgement advances a logical queue head. New waits
    // may be registered while older completions remain queued; reserved
    // completion capacity and FIFO publication order must remain intact.
    {
        GuestProcessSyncRuntime completionQueueRuntime;
        GuestProcessSyncRuntime::Handle writeA = 0, readA = 0;
        GuestProcessSyncRuntime::Handle writeB = 0, readB = 0;
        assert(completionQueueRuntime.createEventPair(writeA, readA) ==
               GuestProcessHandleTable::Result::Success);
        assert(completionQueueRuntime.createEventPair(writeB, readB) ==
               GuestProcessHandleTable::Result::Success);

        std::array<GuestProcessSyncRuntime::Handle, 3> firstHandles{};
        for (size_t i = 0; i < firstHandles.size(); ++i) {
            const uint64_t threadId = 30000 + i;
            assert(completionQueueRuntime.registerThread(threadId, firstHandles[i]));
            assert(completionQueueRuntime.waitSynchronization(
                threadId, {readA}, 0x7000 + i * 4, -1).disposition ==
                GuestProcessSyncRuntime::WaitDisposition::Blocked);
        }
        assert(completionQueueRuntime.signalEvent(writeA) == SvcResult::Success);
        assert(completionQueueRuntime.queuedCompletionCount() == 3);
        const auto first = completionQueueRuntime.peekCompletion();
        assert(first && first->threadId == 30000 && first->sequence == 1);
        assert(completionQueueRuntime.acknowledgeCompletion(first->sequence));
        assert(completionQueueRuntime.completionHeadForTesting() == 1);
        assert(completionQueueRuntime.queuedCompletionCount() == 2);

        std::array<GuestProcessSyncRuntime::Handle, 2> secondHandles{};
        for (size_t i = 0; i < secondHandles.size(); ++i) {
            const uint64_t threadId = 30003 + i;
            assert(completionQueueRuntime.registerThread(threadId, secondHandles[i]));
            assert(completionQueueRuntime.waitSynchronization(
                threadId, {readB}, 0x7010 + i * 4, -1).disposition ==
                GuestProcessSyncRuntime::WaitDisposition::Blocked);
            assert(completionQueueRuntime.completionCapacityForTesting() >=
                   completionQueueRuntime.queuedCompletionCount() +
                   completionQueueRuntime.pendingWaitCount());
        }
        assert(completionQueueRuntime.signalEvent(writeB) == SvcResult::Success);
        assert(completionQueueRuntime.queuedCompletionCount() == 4);

        const std::array<uint64_t, 4> expectedThreads{{30001, 30002, 30003, 30004}};
        const std::array<uint64_t, 4> expectedSequences{{2, 3, 4, 5}};
        for (size_t i = 0; i < expectedThreads.size(); ++i) {
            const auto completion = completionQueueRuntime.peekCompletion();
            assert(completion && completion->threadId == expectedThreads[i]);
            assert(completion->sequence == expectedSequences[i]);
            assert(completionQueueRuntime.acknowledgeCompletion(completion->sequence));
        }
        assert(completionQueueRuntime.queuedCompletionCount() == 0);
        assert(completionQueueRuntime.completionHeadForTesting() == 0);
        assert(completionQueueRuntime.completionCapacityForTesting() >= 4);

        for (const auto handle : firstHandles)
            assert(completionQueueRuntime.closeHandle(handle));
        for (const auto handle : secondHandles)
            assert(completionQueueRuntime.closeHandle(handle));
        for (const auto handle : {writeA, readA, writeB, readB})
            assert(completionQueueRuntime.closeHandle(handle));
        assert(completionQueueRuntime.handleCount() == 0);
    }


    // Phase 1.51: cancellation removes arbitrary waiters from one shared
    // object queue without disturbing FIFO order among the remaining waiters.
    // Every accepted wait stores stable O(1) backlink iterators.
    {
        GuestProcessSyncRuntime waiterUnlinkStressRuntime;
        GuestProcessSyncRuntime::Handle stressWrite = 0, stressRead = 0;
        assert(waiterUnlinkStressRuntime.createEventPair(stressWrite, stressRead) ==
               GuestProcessHandleTable::Result::Success);
        constexpr uint64_t WaiterBase = 40000;
        constexpr size_t WaiterCount = 128;
        constexpr size_t CancelledCount = WaiterCount / 2;
        std::array<GuestProcessSyncRuntime::Handle, WaiterCount> handles{};

        for (size_t i = 0; i < WaiterCount; ++i) {
            const uint64_t threadId = WaiterBase + i;
            assert(waiterUnlinkStressRuntime.registerThread(threadId, handles[i]));
            const auto submission = waiterUnlinkStressRuntime.waitSynchronization(
                threadId, {stressRead}, 0x8000 + i * sizeof(uint32_t), -1);
            assert(submission.disposition ==
                   GuestProcessSyncRuntime::WaitDisposition::Blocked);
        }
        assert(waiterUnlinkStressRuntime.waiterLinkCountForTesting(stressRead) ==
               WaiterCount);

        // Cancel the even-numbered waiters from the middle and front of the
        // queue. Their links must be removed immediately without changing the
        // registration order of the odd-numbered survivors.
        for (size_t i = 0; i < WaiterCount; i += 2)
            assert(waiterUnlinkStressRuntime.cancelSynchronization(handles[i]));
        assert(waiterUnlinkStressRuntime.pendingWaitCount() == CancelledCount);
        assert(waiterUnlinkStressRuntime.waiterLinkCountForTesting(stressRead) ==
               CancelledCount);
        assert(waiterUnlinkStressRuntime.queuedCompletionCount() == CancelledCount);

        assert(waiterUnlinkStressRuntime.signalEvent(stressWrite) == SvcResult::Success);
        assert(waiterUnlinkStressRuntime.pendingWaitCount() == 0);
        assert(waiterUnlinkStressRuntime.waiterLinkCountForTesting(stressRead) == 0);
        assert(waiterUnlinkStressRuntime.queuedCompletionCount() == WaiterCount);

        for (size_t i = 0; i < WaiterCount; ++i) {
            const auto completion = waiterUnlinkStressRuntime.peekCompletion();
            assert(completion);
            if (i < CancelledCount) {
                assert(completion->threadId == WaiterBase + i * 2);
                assert(completion->resultCode ==
                       static_cast<uint32_t>(SvcResult::Cancelled));
            } else {
                assert(completion->threadId ==
                       WaiterBase + (i - CancelledCount) * 2 + 1);
                assert(completion->resultCode ==
                       static_cast<uint32_t>(SvcResult::Success));
            }
            assert(waiterUnlinkStressRuntime.acknowledgeCompletion(completion->sequence));
        }

        for (const auto handle : handles)
            assert(waiterUnlinkStressRuntime.closeHandle(handle));
        assert(waiterUnlinkStressRuntime.closeHandle(stressWrite));
        assert(waiterUnlinkStressRuntime.closeHandle(stressRead));
        assert(waiterUnlinkStressRuntime.handleCount() == 0);
        assert(waiterUnlinkStressRuntime.pendingWaitCount() == 0);
        assert(waiterUnlinkStressRuntime.queuedCompletionCount() == 0);
    }

    // Phase 1.51: a multi-object wait must unlink its backlinks from every
    // object when cancelled; the other waiters on each object remain ordered.
    {
        GuestProcessSyncRuntime multiObjectUnlinkRuntime;
        GuestProcessSyncRuntime::Handle writeA = 0, readA = 0;
        GuestProcessSyncRuntime::Handle writeB = 0, readB = 0;
        assert(multiObjectUnlinkRuntime.createEventPair(writeA, readA) ==
               GuestProcessHandleTable::Result::Success);
        assert(multiObjectUnlinkRuntime.createEventPair(writeB, readB) ==
               GuestProcessHandleTable::Result::Success);

        GuestProcessSyncRuntime::Handle multiHandle = 0;
        GuestProcessSyncRuntime::Handle firstHandle = 0;
        GuestProcessSyncRuntime::Handle secondHandle = 0;
        assert(multiObjectUnlinkRuntime.registerThread(41000, multiHandle));
        assert(multiObjectUnlinkRuntime.registerThread(41001, firstHandle));
        assert(multiObjectUnlinkRuntime.registerThread(41002, secondHandle));

        assert(multiObjectUnlinkRuntime.waitSynchronization(
            41000, {readA, readB}, 0x9000, -1).disposition ==
            GuestProcessSyncRuntime::WaitDisposition::Blocked);
        assert(multiObjectUnlinkRuntime.waitSynchronization(
            41001, {readA}, 0x9004, -1).disposition ==
            GuestProcessSyncRuntime::WaitDisposition::Blocked);
        assert(multiObjectUnlinkRuntime.waitSynchronization(
            41002, {readB}, 0x9008, -1).disposition ==
            GuestProcessSyncRuntime::WaitDisposition::Blocked);

        assert(multiObjectUnlinkRuntime.waiterLinkCountForTesting(readA) == 2);
        assert(multiObjectUnlinkRuntime.waiterLinkCountForTesting(readB) == 2);
        assert(multiObjectUnlinkRuntime.cancelSynchronization(multiHandle));
        assert(multiObjectUnlinkRuntime.waiterLinkCountForTesting(readA) == 1);
        assert(multiObjectUnlinkRuntime.waiterLinkCountForTesting(readB) == 1);
        auto cancelled = multiObjectUnlinkRuntime.peekCompletion();
        assert(cancelled && cancelled->threadId == 41000);
        assert(cancelled->resultCode == static_cast<uint32_t>(SvcResult::Cancelled));
        assert(multiObjectUnlinkRuntime.acknowledgeCompletion(cancelled->sequence));

        assert(multiObjectUnlinkRuntime.signalEvent(writeA) == SvcResult::Success);
        auto first = multiObjectUnlinkRuntime.peekCompletion();
        assert(first && first->threadId == 41001);
        assert(multiObjectUnlinkRuntime.acknowledgeCompletion(first->sequence));
        assert(multiObjectUnlinkRuntime.signalEvent(writeB) == SvcResult::Success);
        auto second = multiObjectUnlinkRuntime.peekCompletion();
        assert(second && second->threadId == 41002);
        assert(multiObjectUnlinkRuntime.acknowledgeCompletion(second->sequence));

        for (const auto handle : {multiHandle, firstHandle, secondHandle,
                                  writeA, readA, writeB, readB})
            assert(multiObjectUnlinkRuntime.closeHandle(handle));
        assert(multiObjectUnlinkRuntime.handleCount() == 0);
        assert(multiObjectUnlinkRuntime.pendingWaitCount() == 0);
        assert(multiObjectUnlinkRuntime.queuedCompletionCount() == 0);
    }

    // Phase 1.43: repeat duplicate/close interleavings while a pending wait
    // retains the underlying thread object. All runtime API calls are
    // intentionally serialized, matching the executor ownership contract.
    GuestProcessSyncRuntime aliasLifecycleStressRuntime;
    constexpr size_t AliasLifecycleCycles = 128;
    for (size_t cycle = 0; cycle < AliasLifecycleCycles; ++cycle) {
        constexpr uint64_t ReusedTargetThreadId = 3000;
        constexpr uint64_t ReusedObserverThreadId = 3001;
        GuestProcessSyncRuntime::Handle primary = 0;
        GuestProcessSyncRuntime::Handle aliasA = 0, aliasB = 0, aliasC = 0;
        GuestProcessSyncRuntime::Handle observer = 0;
        assert(aliasLifecycleStressRuntime.registerThread(
            ReusedTargetThreadId, primary));
        assert(aliasLifecycleStressRuntime.duplicateHandle(primary, aliasA));
        assert(aliasLifecycleStressRuntime.duplicateHandle(aliasA, aliasB));
        assert(aliasLifecycleStressRuntime.duplicateHandle(aliasB, aliasC));
        assert(aliasLifecycleStressRuntime.registerThread(
            ReusedObserverThreadId, observer));
        std::shared_ptr<GuestThreadSyncObject> retainedTarget;
        assert(aliasLifecycleStressRuntime.handleTable().getThread(
            primary, retainedTarget) == GuestProcessHandleTable::Result::Success);
        assert(aliasLifecycleStressRuntime.handleTable().referenceCount(
            retainedTarget) == 4);
        assert(aliasLifecycleStressRuntime.waitSynchronization(
            ReusedObserverThreadId, {aliasB}, 0x5000 + cycle * 4, -1).disposition ==
            GuestProcessSyncRuntime::WaitDisposition::Blocked);

        // Closing the original mapped handle must re-home the lookup to a
        // surviving alias. Duplicating that alias after the close must still
        // produce a valid independent handle to the same object.
        assert(aliasLifecycleStressRuntime.closeHandle(primary));
        GuestProcessSyncRuntime::Handle duplicateFromClosedPrimary = 0xFFFFFFFFu;
        assert(!aliasLifecycleStressRuntime.duplicateHandle(
            primary, duplicateFromClosedPrimary));
        assert(duplicateFromClosedPrimary == 0);
        GuestProcessSyncRuntime::Handle mappedAfterPrimaryClose = 0;
        assert(aliasLifecycleStressRuntime.threadHandle(
            ReusedTargetThreadId, mappedAfterPrimaryClose));
        assert(aliasLifecycleStressRuntime.handleTable().isValid(
            mappedAfterPrimaryClose));
        GuestProcessSyncRuntime::Handle aliasD = 0;
        assert(aliasLifecycleStressRuntime.duplicateHandle(
            mappedAfterPrimaryClose, aliasD));
        assert(aliasLifecycleStressRuntime.handleTable().referenceCount(
            retainedTarget) == 4);
        assert(aliasLifecycleStressRuntime.closeHandle(mappedAfterPrimaryClose));
        GuestProcessSyncRuntime::Handle duplicateFromClosedAlias = 0xFFFFFFFFu;
        assert(!aliasLifecycleStressRuntime.duplicateHandle(
            mappedAfterPrimaryClose, duplicateFromClosedAlias));
        assert(duplicateFromClosedAlias == 0);
        GuestProcessSyncRuntime::Handle mappedAfterAliasClose = 0;
        assert(aliasLifecycleStressRuntime.threadHandle(
            ReusedTargetThreadId, mappedAfterAliasClose));
        assert(mappedAfterAliasClose != mappedAfterPrimaryClose);
        assert(aliasLifecycleStressRuntime.handleTable().isValid(
            mappedAfterAliasClose));
        assert(aliasLifecycleStressRuntime.handleTable().referenceCount(
            retainedTarget) == 3);

        // Close every remaining guest alias before terminating the thread.
        // The pending observer wait and runtime live-thread record must retain
        // the object until termination publishes the observer completion.
        for (const auto handle : {aliasA, aliasB, aliasC, aliasD}) {
            if (!aliasLifecycleStressRuntime.handleTable().isValid(handle))
                continue;
            assert(aliasLifecycleStressRuntime.closeHandle(handle));
            const size_t remaining =
                aliasLifecycleStressRuntime.handleTable().referenceCount(
                    retainedTarget);
            if (remaining != 0) {
                GuestProcessSyncRuntime::Handle rehomed = 0;
                assert(aliasLifecycleStressRuntime.threadHandle(
                    ReusedTargetThreadId, rehomed));
                assert(aliasLifecycleStressRuntime.handleTable().isValid(rehomed));
            }
        }
        assert(aliasLifecycleStressRuntime.handleTable().referenceCount(
            retainedTarget) == 0);
        assert(!aliasLifecycleStressRuntime.threadHandle(
            ReusedTargetThreadId, mappedAfterAliasClose));
        GuestProcessSyncRuntime::Handle duplicateAfterFinalClose = 0xFFFFFFFFu;
        assert(!aliasLifecycleStressRuntime.duplicateHandle(
            aliasD, duplicateAfterFinalClose));
        assert(duplicateAfterFinalClose == 0);
        assert(aliasLifecycleStressRuntime.canTerminateThread(
            ReusedTargetThreadId));
        assert(aliasLifecycleStressRuntime.handleCount() == 1);
        assert(aliasLifecycleStressRuntime.terminateThread(ReusedTargetThreadId));
        assert(!aliasLifecycleStressRuntime.canTerminateThread(
            ReusedTargetThreadId));
        assert(aliasLifecycleStressRuntime.queuedCompletionCount() == 1);
        auto aliasLifecycleCompletion =
            aliasLifecycleStressRuntime.peekCompletion();
        assert(aliasLifecycleCompletion &&
               aliasLifecycleCompletion->threadId == ReusedObserverThreadId);
        assert(aliasLifecycleStressRuntime.acknowledgeCompletion(
            aliasLifecycleCompletion->sequence));
        assert(aliasLifecycleStressRuntime.pendingWaitCount() == 0);
        assert(!aliasLifecycleStressRuntime.threadHandle(
            ReusedTargetThreadId, mappedAfterAliasClose));

        // Re-registering the same guest thread ID after final reclamation must
        // allocate a fresh numeric handle, never revive an alias from the cycle.
        GuestProcessSyncRuntime::Handle replacementThread = 0;
        assert(aliasLifecycleStressRuntime.registerThread(
            ReusedTargetThreadId, replacementThread));
        for (const auto stale : {primary, aliasA, aliasB, aliasC, aliasD}) {
            assert(replacementThread != stale);
            assert(!aliasLifecycleStressRuntime.handleTable().isValid(stale));
        }
        assert(aliasLifecycleStressRuntime.terminateThread(ReusedTargetThreadId));
        assert(aliasLifecycleStressRuntime.closeHandle(replacementThread));
        assert(aliasLifecycleStressRuntime.terminateThread(ReusedObserverThreadId));
        assert(aliasLifecycleStressRuntime.closeHandle(observer));
        assert(aliasLifecycleStressRuntime.handleCount() == 0);
        assert(aliasLifecycleStressRuntime.pendingWaitCount() == 0);
        assert(aliasLifecycleStressRuntime.queuedCompletionCount() == 0);
    }

    // Process-owned thread lifecycle stress: two children wait on each other,
    // two external observers wait on the child handles, and guest aliases are
    // closed in different orders before process exit. Teardown must discard the
    // child waits first, then publish only the external observer completions.
    GuestProcessSyncRuntime processAliasLifecycleStressRuntime;
    constexpr size_t ProcessAliasLifecycleCycles = 64;
    for (size_t cycle = 0; cycle < ProcessAliasLifecycleCycles; ++cycle) {
        const uint64_t childAId = 10000 + cycle * 2;
        const uint64_t childBId = childAId + 1;
        const uint64_t observerAId = 20000 + cycle * 2;
        const uint64_t observerBId = observerAId + 1;
        GuestProcessSyncRuntime::Handle processPrimary = 0;
        GuestProcessSyncRuntime::Handle processAliasA = 0, processAliasB = 0;
        uint64_t processAliasId = 0;
        assert(processAliasLifecycleStressRuntime.createProcessObject(
            processPrimary, processAliasId));
        assert(processAliasLifecycleStressRuntime.duplicateHandle(
            processPrimary, processAliasA));
        assert(processAliasLifecycleStressRuntime.duplicateHandle(
            processAliasA, processAliasB));
        assert(processAliasLifecycleStressRuntime.closeHandle(processPrimary));
        assert(processAliasLifecycleStressRuntime.closeHandle(processAliasA));
        GuestProcessSyncRuntime::Handle processAliasC = 0;
        assert(processAliasLifecycleStressRuntime.duplicateHandle(
            processAliasB, processAliasC));
        assert(processAliasLifecycleStressRuntime.closeHandle(processAliasB));
        GuestProcessSyncRuntime::Handle duplicateFromClosedProcessAlias = 0xFFFFFFFFu;
        assert(!processAliasLifecycleStressRuntime.duplicateHandle(
            processAliasB, duplicateFromClosedProcessAlias));
        assert(duplicateFromClosedProcessAlias == 0);

        GuestProcessSyncRuntime::Handle childAPrimary = 0, childAAlias = 0;
        GuestProcessSyncRuntime::Handle childBPrimary = 0, childBAlias = 0;
        GuestProcessSyncRuntime::Handle observerA = 0, observerB = 0;
        assert(processAliasLifecycleStressRuntime.registerProcessThread(
            processAliasId, childAId, childAPrimary));
        assert(processAliasLifecycleStressRuntime.registerProcessThread(
            processAliasId, childBId, childBPrimary));
        assert(processAliasLifecycleStressRuntime.duplicateHandle(
            childAPrimary, childAAlias));
        assert(processAliasLifecycleStressRuntime.duplicateHandle(
            childBPrimary, childBAlias));
        assert(processAliasLifecycleStressRuntime.registerThread(
            observerAId, observerA));
        assert(processAliasLifecycleStressRuntime.registerThread(
            observerBId, observerB));

        assert(processAliasLifecycleStressRuntime.waitSynchronization(
            childAId, {childBAlias}, 0x6000 + cycle * 16, -1).disposition ==
            GuestProcessSyncRuntime::WaitDisposition::Blocked);
        assert(processAliasLifecycleStressRuntime.waitSynchronization(
            childBId, {childAAlias}, 0x6004 + cycle * 16, -1).disposition ==
            GuestProcessSyncRuntime::WaitDisposition::Blocked);
        assert(processAliasLifecycleStressRuntime.waitSynchronization(
            observerAId, {childAAlias}, 0x6008 + cycle * 16, -1).disposition ==
            GuestProcessSyncRuntime::WaitDisposition::Blocked);
        assert(processAliasLifecycleStressRuntime.waitSynchronization(
            observerBId, {childBAlias}, 0x600C + cycle * 16, -1).disposition ==
            GuestProcessSyncRuntime::WaitDisposition::Blocked);
        assert(processAliasLifecycleStressRuntime.pendingWaitCount() == 4);

        // Remove the originally registered child handles. The duplicated
        // aliases become the cached lookup handles and remain externally waitable.
        assert(processAliasLifecycleStressRuntime.closeHandle(childAPrimary));
        assert(processAliasLifecycleStressRuntime.closeHandle(childBPrimary));
        GuestProcessSyncRuntime::Handle duplicateFromClosedChild = 0xFFFFFFFFu;
        assert(!processAliasLifecycleStressRuntime.duplicateHandle(
            childAPrimary, duplicateFromClosedChild));
        assert(duplicateFromClosedChild == 0);
        GuestProcessSyncRuntime::Handle mappedChildA = 0, mappedChildB = 0;
        assert(processAliasLifecycleStressRuntime.threadHandle(
            childAId, mappedChildA));
        assert(processAliasLifecycleStressRuntime.threadHandle(
            childBId, mappedChildB));
        assert(mappedChildA == childAAlias && mappedChildB == childBAlias);
        assert(processAliasLifecycleStressRuntime.closeHandle(processAliasB) == false);
        assert(processAliasLifecycleStressRuntime.handleTable().isValid(processAliasC));
        assert(processAliasLifecycleStressRuntime.terminateProcess(processAliasC));
        assert(processAliasLifecycleStressRuntime.processThreadCount(processAliasId) == 0);
        assert(processAliasLifecycleStressRuntime.pendingWaitCount() == 0);
        assert(processAliasLifecycleStressRuntime.queuedCompletionCount() == 2);
        assert(!processAliasLifecycleStressRuntime.canTerminateThread(childAId));
        assert(!processAliasLifecycleStressRuntime.canTerminateThread(childBId));
        assert(processAliasLifecycleStressRuntime.handleTable().isValid(childAAlias));
        assert(processAliasLifecycleStressRuntime.handleTable().isValid(childBAlias));
        std::shared_ptr<GuestThreadSyncObject> exitedChildA, exitedChildB;
        assert(processAliasLifecycleStressRuntime.handleTable().getThread(
            childAAlias, exitedChildA) == GuestProcessHandleTable::Result::Success);
        assert(processAliasLifecycleStressRuntime.handleTable().getThread(
            childBAlias, exitedChildB) == GuestProcessHandleTable::Result::Success);
        assert(exitedChildA->isSignaled() && exitedChildB->isSignaled());
        bool sawObserverACompletion = false, sawObserverBCompletion = false;
        for (size_t i = 0; i < 2; ++i) {
            const auto completion =
                processAliasLifecycleStressRuntime.peekCompletion();
            assert(completion);
            assert(completion->threadId == observerAId ||
                   completion->threadId == observerBId);
            if (completion->threadId == observerAId) {
                assert(!sawObserverACompletion);
                sawObserverACompletion = true;
            } else {
                assert(!sawObserverBCompletion);
                sawObserverBCompletion = true;
            }
            assert(processAliasLifecycleStressRuntime.acknowledgeCompletion(
                completion->sequence));
        }
        assert(sawObserverACompletion && sawObserverBCompletion);
        assert(processAliasLifecycleStressRuntime.closeHandle(childAAlias));
        assert(processAliasLifecycleStressRuntime.closeHandle(childBAlias));
        assert(!processAliasLifecycleStressRuntime.threadHandle(
            childAId, mappedChildA));
        assert(!processAliasLifecycleStressRuntime.threadHandle(
            childBId, mappedChildB));
        assert(processAliasLifecycleStressRuntime.closeHandle(processAliasC));
        assert(processAliasLifecycleStressRuntime.processCount() == 0);
        assert(processAliasLifecycleStressRuntime.terminateThread(observerAId));
        assert(processAliasLifecycleStressRuntime.terminateThread(observerBId));
        assert(processAliasLifecycleStressRuntime.closeHandle(observerA));
        assert(processAliasLifecycleStressRuntime.closeHandle(observerB));
        assert(processAliasLifecycleStressRuntime.handleCount() == 0);
        assert(processAliasLifecycleStressRuntime.pendingWaitCount() == 0);
        assert(processAliasLifecycleStressRuntime.queuedCompletionCount() == 0);
    }

    return 0;
}
