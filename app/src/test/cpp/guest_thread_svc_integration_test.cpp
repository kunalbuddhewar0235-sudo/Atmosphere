#include "guest_process_scheduler.h"
#include "guest_thread_svc_handlers.h"
#include "guest_npdm_thread_affinity.h"
#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <memory>
#include <vector>

using namespace peanuts::cpu;
using namespace peanuts::runtime;


class RejectOneWriteAddressSpace final : public GuestAddressSpace {
public:
    RejectOneWriteAddressSpace(GuestAddressSpace& backing, uint64_t rejectedAddress)
        : backing_(backing), rejectedAddress_(rejectedAddress) {}

    bool read(uint64_t address, uint8_t* destination, size_t size) override {
        return backing_.read(address, destination, size);
    }
    bool write(uint64_t address, const uint8_t* source, size_t size) override {
        if (address == rejectedAddress_) return false;
        return backing_.write(address, source, size);
    }
    bool validateWrite(uint64_t address, size_t size) const override {
        return backing_.validateWrite(address, size);
    }
    GuestCompareWriteResult compareWrite(uint64_t address, const uint8_t* expected,
        const uint8_t* desired, size_t size) override {
        return backing_.compareWrite(address, expected, desired, size);
    }
    bool fetchCode(uint64_t address, uint32_t& instruction) override {
        return backing_.fetchCode(address, instruction);
    }
private:
    GuestAddressSpace& backing_;
    uint64_t rejectedAddress_;
};

class ThreadSvcTestExecutor {
public:
    using Session = GuestProcessSession;
    using ThreadRecord = Session::ThreadRecord;
    enum class GuestThreadStartResult : uint8_t { Started, InvalidHandle, InvalidState };

    bool configureGuestThreadCoreAffinity(uint32_t coreMask, int32_t idealCoreId) {
        constexpr uint32_t allCores =
            (uint32_t{1} << GuestThreadSvcAbi::VirtualCoreCount) - 1u;
        if (session_.state() != Session::State::Empty || coreMask == 0 ||
            (coreMask & ~allCores) != 0 || idealCoreId < 0 ||
            idealCoreId >= GuestThreadSvcAbi::VirtualCoreCount ||
            (coreMask & (uint32_t{1} << static_cast<uint32_t>(idealCoreId))) == 0)
            return false;
        coreMask_ = coreMask;
        idealCoreId_ = idealCoreId;
        return true;
    }

    bool resolveGuestThreadCoreId(uint32_t requestedCore, int32_t& outCoreId) const {
        uint32_t resolved = requestedCore;
        if (requestedCore == static_cast<uint32_t>(
                GuestThreadSvcAbi::IdealCoreUseProcessValue))
            resolved = static_cast<uint32_t>(idealCoreId_);
        if (resolved >= static_cast<uint32_t>(GuestThreadSvcAbi::VirtualCoreCount) ||
            (coreMask_ & (uint32_t{1} << resolved)) == 0)
            return false;
        outCoreId = static_cast<int32_t>(resolved);
        return true;
    }

    bool configureGuestThreadProfile(const GuestNpdmThreadAffinity& profile) {
        constexpr uint32_t allCores =
            (uint32_t{1} << GuestThreadSvcAbi::VirtualCoreCount) - 1u;
        if (session_.state() != Session::State::Empty || profile.coreMask == 0 ||
            (profile.coreMask & ~allCores) != 0 || profile.idealCoreId < 0 ||
            profile.idealCoreId >= GuestThreadSvcAbi::VirtualCoreCount ||
            (profile.coreMask & (uint32_t{1} <<
                static_cast<uint32_t>(profile.idealCoreId))) == 0 ||
            profile.minimumThreadPriority < 4 ||
            profile.minimumThreadPriority > profile.maximumThreadPriority ||
            profile.maximumThreadPriority > GuestThreadSvcAbi::LowestPriority ||
            profile.mainThreadPriority < profile.minimumThreadPriority ||
            profile.mainThreadPriority > profile.maximumThreadPriority)
            return false;
        coreMask_ = profile.coreMask;
        idealCoreId_ = profile.idealCoreId;
        minimumThreadPriority_ = profile.minimumThreadPriority;
        maximumThreadPriority_ = profile.maximumThreadPriority;
        mainThreadPriority_ = profile.mainThreadPriority;
        return true;
    }

    bool isGuestThreadPriorityAllowed(int32_t priority) const {
        return priority >= minimumThreadPriority_ && priority <= maximumThreadPriority_;
    }

    bool initialize() {
        auto memory = std::make_unique<MappedGuestAddressSpace>(8192);
        const uint8_t code[4] = {0x1F, 0x20, 0x03, 0xD5};
        if (!memory->map(0x1000, sizeof(code),
                         GuestMemoryPermission::Read | GuestMemoryPermission::Execute,
                         code) ||
            !memory->map(0x2000, 0x1000,
                         GuestMemoryPermission::Read | GuestMemoryPermission::Write))
            return false;
        memory_ = memory.get();
        if (!session_.create(std::move(memory)) ||
            !session_.beginLoading() || !session_.finishLoading()) return false;

        A64ThreadState parent{};
        parent.pc = 0x1000;
        parent.sp = 0x3000;
        parent.fpcr = 0xA500u;
        parent.fpsr = 0x5A00u;
        if (!session_.addThread(1, parent)) return false;
        GuestProcessSyncRuntime::Handle handle = 0;
        if (!syncRuntime_.registerThread(1, handle)) return false;
        return registerGuestThreadSvcHandlers(dispatcher_, *this, *memory_) ==
               GuestSvcDisposition::Handled;
    }

    using CreateResult = GuestThreadSvcAbi::CreateResult;

    bool hasGuestThreadCapacity() const { return capacityAvailable_; }
    void setCapacityAvailable(bool available) { capacityAvailable_ = available; }
    void setDiscardFailure(bool fail) { discardFailure_ = fail; }
    size_t threadCount() const { return session_.threadCount(); }

    CreateResult createGuestThread(uint64_t creatorId, uint64_t entry,
                           uint64_t argument, uint64_t stackPointer,
                           int32_t priority, int32_t coreId,
                           uint64_t& outId,
                           GuestProcessSyncRuntime::Handle& outHandle) {
        outId = 0;
        outHandle = 0;
        ThreadRecord creator{};
        if (!session_.thread(creatorId, creator) ||
            creator.state != Session::ThreadState::Ready)
            return CreateResult::InvalidState;
        if (!capacityAvailable_) return CreateResult::LimitReached;
        if (syncRuntime_.handleCount() >= GuestProcessHandleTable::MaxTableSize)
            return CreateResult::OutOfHandles;
        A64ThreadState context{};
        context.pc = entry;
        context.sp = stackPointer;
        context.x[0] = argument;
        context.fpcr = creator.context.fpcr;
        context.fpsr = creator.context.fpsr;
        const uint64_t id = nextId_++;
        if (!session_.addThread(id, context, Session::ThreadState::Initialized,
                                priority, coreId))
            return CreateResult::OutOfResource;
        if (!syncRuntime_.registerThread(id, outHandle)) {
            assert(session_.removeInitializedThread(id));
            return syncRuntime_.handleCount() >= GuestProcessHandleTable::MaxTableSize
                ? CreateResult::OutOfHandles : CreateResult::OutOfResource;
        }
        outId = id;
        return CreateResult::Created;
    }

    bool discardUnstartedGuestThread(uint64_t id,
                                     GuestProcessSyncRuntime::Handle handle) {
        if (discardFailure_) return false;
        if (!syncRuntime_.discardUnstartedThread(id, handle)) return false;
        return session_.removeInitializedThread(id);
    }

    GuestThreadStartResult startGuestThread(
        GuestProcessSyncRuntime::Handle handle) {
        uint64_t id = 0;
        if (!syncRuntime_.threadIdForHandle(handle, id))
            return GuestThreadStartResult::InvalidHandle;
        ThreadRecord record{};
        if (!session_.thread(id, record))
            return GuestThreadStartResult::InvalidHandle;
        if (record.state != Session::ThreadState::Initialized)
            return GuestThreadStartResult::InvalidState;
        return session_.startCreatedThread(id)
            ? GuestThreadStartResult::Started : GuestThreadStartResult::InvalidState;
    }

    GuestSvcResult dispatchSvc(uint64_t id, const ExitRecord& exit) {
        if (exit.kind != ExitKind::SupervisorCall)
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        ThreadRecord record{};
        if (!session_.thread(id, record) ||
            record.state != Session::ThreadState::Ready ||
            record.lastExit.kind != ExitKind::SupervisorCall ||
            record.lastExit.svcNumber != exit.svcNumber ||
            record.lastExit.guestPc != exit.guestPc)
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        GuestSvcContext context{};
        if (!makeGuestSvcContext(exit, record.context, context))
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        context.threadId = id;
        const auto result = dispatcher_.dispatch(exit.svcNumber, context);
        if (result.disposition == GuestSvcDisposition::Handled) {
            for (unsigned i = 0; i < 8; ++i) record.context.x[i] = context.x[i];
            if (!session_.updateReadyThreadContext(id, record.context))
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
        }
        return result;
    }

    ExitRecord runSlice(uint64_t id, uint64_t budget) {
        ExitRecord exit{};
        exit.kind = ExitKind::InvalidRequest;
        if (budget == 0 || !session_.startThread(id)) return exit;
        ThreadRecord record{};
        if (!session_.thread(id, record)) return exit;
        record.context.pc += 4;
        exit.kind = ExitKind::SupervisorCall;
        exit.svcNumber = nextSvc_;
        exit.guestPc = record.context.pc;
        nextSvc_ = 0;
        if (!session_.saveThreadExit(id, record.context, exit)) {
            exit.kind = ExitKind::UnexpectedHalt;
            session_.saveThreadExit(id, record.context, exit);
        }
        return exit;
    }

    void setNextSvc(uint32_t svc) { nextSvc_ = svc; }
    bool setRegisterX0(uint64_t id, uint64_t value) {
        ThreadRecord record{};
        if (!session_.thread(id, record) ||
            record.state != Session::ThreadState::Ready) return false;
        record.context.x[0] = value;
        return session_.updateReadyThreadContext(id, record.context);
    }
    bool thread(uint64_t id, ThreadRecord& out) const { return session_.thread(id, out); }
    Session::State state() const { return session_.state(); }
    std::vector<uint64_t> readyThreadIds() const { return session_.readyThreadIds(); }
    GuestProcessSyncRuntime& syncRuntime() { return syncRuntime_; }
    peanuts::cpu::GuestAddressSpace* addressSpace() { return memory_; }
    bool resumeThread(uint64_t id) { return session_.resumeThread(id); }
    bool resumeThreadWithContext(
        uint64_t id, const A64ThreadState& context) {
        return session_.resumeThreadWithContext(id, context);
    }
    MappedGuestAddressSpace& memory() { return *memory_; }

private:
    uint32_t coreMask_ = (uint32_t{1} << GuestThreadSvcAbi::VirtualCoreCount) - 1u;
    int32_t idealCoreId_ = 0;
    int32_t minimumThreadPriority_ = 4;
    int32_t maximumThreadPriority_ = GuestThreadSvcAbi::LowestPriority;
    int32_t mainThreadPriority_ = 4;
    bool capacityAvailable_ = true;
    bool discardFailure_ = false;
    Session session_;
    GuestProcessSyncRuntime syncRuntime_;
    GuestSvcDispatcher dispatcher_;
    MappedGuestAddressSpace* memory_ = nullptr;
    uint64_t nextId_ = 2;
    uint32_t nextSvc_ = 0;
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
    using Result = GuestThreadSvcAbi::Result;
    using Scheduler = GuestRoundRobinScheduler<ThreadSvcTestExecutor>;
    using Disposition = Scheduler::Disposition;

    ThreadSvcTestExecutor executor;
    assert(executor.initialize());

    GuestSvcDispatcher dispatcher;
    assert(registerGuestThreadSvcHandlers(
        dispatcher, executor, executor.memory()) == GuestSvcDisposition::Handled);

    GuestSvcContext create{};
    create.threadId = 1;
    create.x[0] = 0x2000;
    create.x[1] = 0x1000;
    create.x[2] = 0xCAFEBABE;
    create.x[3] = 0x3008;
    create.x[4] = 30;
    create.x[5] = static_cast<uint64_t>(static_cast<int64_t>(-2));
    auto result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), create);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(create.x[0] == static_cast<uint32_t>(Result::Success));
    const uint32_t threadHandle = readU32(executor.memory(), 0x2000);
    assert(threadHandle != 0);

    uint64_t childId = 0;
    assert(executor.syncRuntime().threadIdForHandle(threadHandle, childId));
    ThreadSvcTestExecutor::ThreadRecord child{};
    assert(executor.thread(childId, child));
    assert(child.state == GuestProcessSession::ThreadState::Initialized);
    assert(child.context.pc == 0x1000 && child.context.sp == 0x3000);
    assert(child.context.x[0] == 0xCAFEBABE);
    assert(child.context.fpcr == 0xA500u && child.context.fpsr == 0x5A00u);
    assert(child.priority == 30 && child.idealCoreId == 0);

    // StartThread is dispatched at the parent service boundary. The scheduler
    // must discover and enqueue the newly Ready child exactly once.
    assert(executor.setRegisterX0(1, threadHandle));
    executor.setNextSvc(static_cast<uint32_t>(HorizonThreadSvcId::StartThread));
    Scheduler scheduler(executor);
    assert(scheduler.enqueueReadyThread(1));
    const auto step = scheduler.runNextSliceWithServices(1);
    assert(step.disposition == Disposition::ServiceHandled);
    assert(step.serviceDisposition == GuestSvcDisposition::Handled);
    assert(scheduler.contains(childId));
    assert(scheduler.contains(1));
    assert(scheduler.pendingCount() == 2);

    GuestSvcContext duplicateStart{};
    duplicateStart.x[0] = threadHandle;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::StartThread), duplicateStart);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(duplicateStart.x[0] == static_cast<uint32_t>(Result::InvalidState));
    assert(executor.syncRuntime().closeHandle(threadHandle));
    GuestSvcContext closedStart{};
    closedStart.x[0] = threadHandle;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::StartThread), closedStart);
    assert(closedStart.x[0] == static_cast<uint32_t>(Result::InvalidHandle));

    // Invalid guest memory, priority, core and handle inputs fail without
    // allocating another process object.
    const size_t before = executor.syncRuntime().handleCount();
    const size_t beforeThreads = executor.threadCount();
    GuestSvcContext badPointer{};
    // Direct dispatcher tests must supply the identity that the production
    // executor adds at the guest SVC boundary.
    badPointer.threadId = 1;
    badPointer.x[0] = 0x9000;
    badPointer.x[1] = 0x1000;
    badPointer.x[3] = 0x3000;
    badPointer.x[4] = 10;
    badPointer.x[5] = 0;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), badPointer);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(badPointer.x[0] == static_cast<uint32_t>(Result::InvalidPointer));
    assert(executor.syncRuntime().handleCount() == before);
    assert(executor.threadCount() == beforeThreads);

    GuestSvcContext badPriority{};
    badPriority.x[0] = 0x2000;
    badPriority.x[1] = 0x1000;
    badPriority.x[3] = 0x3000;
    badPriority.x[4] = 64;
    badPriority.x[5] = 0;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), badPriority);
    assert(badPriority.x[0] == static_cast<uint32_t>(Result::InvalidPriority));
    assert(executor.syncRuntime().handleCount() == before);

    GuestSvcContext negativePriority{};
    negativePriority.x[0] = 0x2000;
    negativePriority.x[1] = 0x1000;
    negativePriority.x[3] = 0x3000;
    negativePriority.x[4] = 0xFFFFFFFFu;
    negativePriority.x[5] = 0;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), negativePriority);
    assert(negativePriority.x[0] == static_cast<uint32_t>(Result::InvalidPriority));
    assert(executor.syncRuntime().handleCount() == before);

    GuestSvcContext badCore{};
    badCore.x[0] = 0x2000;
    badCore.x[1] = 0x1000;
    badCore.x[3] = 0x3000;
    badCore.x[4] = 10;
    badCore.x[5] = 4;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), badCore);
    assert(badCore.x[0] == static_cast<uint32_t>(Result::InvalidCoreId));
    assert(executor.syncRuntime().handleCount() == before);

    GuestSvcContext negativeCore{};
    negativeCore.x[0] = 0x2000;
    negativeCore.x[1] = 0x1000;
    negativeCore.x[3] = 0x3000;
    negativeCore.x[4] = 10;
    negativeCore.x[5] = 0xFFFFFFFFu;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), negativeCore);
    assert(negativeCore.x[0] == static_cast<uint32_t>(Result::InvalidCoreId));
    assert(executor.syncRuntime().handleCount() == before);

    GuestSvcContext invalidHandle{};
    invalidHandle.x[0] = 0xFFFFFFFFu;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::StartThread), invalidHandle);
    assert(invalidHandle.x[0] == static_cast<uint32_t>(Result::InvalidHandle));

    // A failed guest write after successful validation must roll back the
    // just-created thread, its handle object and its session record.
    ThreadSvcTestExecutor rollbackExecutor;
    assert(rollbackExecutor.initialize());
    RejectOneWriteAddressSpace rejectingMemory(rollbackExecutor.memory(), 0x2000);
    GuestSvcDispatcher rollbackDispatcher;
    assert(registerGuestThreadSvcHandlers(
        rollbackDispatcher, rollbackExecutor, rejectingMemory) ==
        GuestSvcDisposition::Handled);
    const size_t rollbackHandlesBefore = rollbackExecutor.syncRuntime().handleCount();
    const size_t rollbackThreadsBefore = rollbackExecutor.threadCount();
    GuestSvcContext outputWriteFailure{};
    outputWriteFailure.threadId = 1;
    outputWriteFailure.x[0] = 0x2000;
    outputWriteFailure.x[1] = 0x1000;
    outputWriteFailure.x[2] = 0x1234;
    outputWriteFailure.x[3] = 0x3008;
    outputWriteFailure.x[4] = 63;
    outputWriteFailure.x[5] = 3;
    result = rollbackDispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), outputWriteFailure);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(outputWriteFailure.x[0] == static_cast<uint32_t>(Result::InvalidPointer));
    assert(rollbackExecutor.syncRuntime().handleCount() == rollbackHandlesBefore);
    assert(rollbackExecutor.threadCount() == rollbackThreadsBefore);

    // If rollback itself fails, do not disguise a partial registration as
    // an ordinary InvalidPointer result. The caller's dispatcher must fault.
    ThreadSvcTestExecutor failedRollbackExecutor;
    assert(failedRollbackExecutor.initialize());
    RejectOneWriteAddressSpace failedRollbackMemory(
        failedRollbackExecutor.memory(), 0x2000);
    GuestSvcDispatcher failedRollbackDispatcher;
    assert(registerGuestThreadSvcHandlers(
        failedRollbackDispatcher, failedRollbackExecutor, failedRollbackMemory) ==
        GuestSvcDisposition::Handled);
    failedRollbackExecutor.setDiscardFailure(true);
    GuestSvcContext rollbackCannotComplete{};
    rollbackCannotComplete.threadId = 1;
    rollbackCannotComplete.x[0] = 0x2000;
    rollbackCannotComplete.x[1] = 0x1000;
    rollbackCannotComplete.x[2] = 0x5678;
    rollbackCannotComplete.x[3] = 0x3008;
    rollbackCannotComplete.x[4] = 20;
    rollbackCannotComplete.x[5] = 0;
    result = failedRollbackDispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), rollbackCannotComplete);
    assert(result.disposition == GuestSvcDisposition::Invalid);
    assert(failedRollbackExecutor.threadCount() == 2);
    assert(failedRollbackExecutor.syncRuntime().handleCount() == 2);

    // The SVC distinguishes the process thread quota from an exhausted handle table.
    ThreadSvcTestExecutor exhaustedExecutor;
    assert(exhaustedExecutor.initialize());
    GuestSvcDispatcher exhaustedDispatcher;
    assert(registerGuestThreadSvcHandlers(
        exhaustedDispatcher, exhaustedExecutor, exhaustedExecutor.memory()) ==
        GuestSvcDisposition::Handled);
    exhaustedExecutor.setCapacityAvailable(false);
    GuestSvcContext limitReached{};
    limitReached.threadId = 1;
    limitReached.x[0] = 0x2000;
    limitReached.x[1] = 0x1000;
    limitReached.x[3] = 0x3000;
    limitReached.x[4] = 10;
    limitReached.x[5] = 0;
    result = exhaustedDispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), limitReached);
    assert(limitReached.x[0] == static_cast<uint32_t>(Result::LimitReached));
    assert(exhaustedExecutor.threadCount() == 1);
    assert(exhaustedExecutor.syncRuntime().handleCount() == 1);

    exhaustedExecutor.setCapacityAvailable(true);
    std::vector<GuestProcessSyncRuntime::Handle> fillers;
    while (exhaustedExecutor.syncRuntime().handleCount() <
           GuestProcessHandleTable::MaxTableSize) {
        GuestProcessSyncRuntime::Handle event = 0;
        assert(exhaustedExecutor.syncRuntime().createEvent(event));
        fillers.push_back(event);
    }
    GuestSvcContext noHandles{};
    noHandles.threadId = 1;
    noHandles.x[0] = 0x2000;
    noHandles.x[1] = 0x1000;
    noHandles.x[3] = 0x3000;
    noHandles.x[4] = 10;
    noHandles.x[5] = 0;
    result = exhaustedDispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), noHandles);
    assert(noHandles.x[0] == static_cast<uint32_t>(Result::OutOfHandles));
    assert(exhaustedExecutor.threadCount() == 1);
    assert(exhaustedExecutor.syncRuntime().handleCount() ==
           GuestProcessHandleTable::MaxTableSize);
    for (auto handle : fillers) assert(exhaustedExecutor.syncRuntime().closeHandle(handle));
    assert(exhaustedExecutor.syncRuntime().handleCount() == 1);

    // Invalid creator/state is not misreported as resource exhaustion.
    GuestSvcContext invalidCreator{};
    invalidCreator.threadId = 0xDEAD;
    invalidCreator.x[0] = 0x2000;
    invalidCreator.x[1] = 0x1000;
    invalidCreator.x[3] = 0x3000;
    invalidCreator.x[4] = 10;
    invalidCreator.x[5] = 0;
    result = exhaustedDispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), invalidCreator);
    assert(invalidCreator.x[0] == static_cast<uint32_t>(Result::InvalidState));
    assert(exhaustedExecutor.threadCount() == 1);
    assert(exhaustedExecutor.syncRuntime().handleCount() == 1);

    // The process-ideal-core sentinel and the process priority range must
    // both come from the parsed NPDM policy. Explicit core/priority requests
    // outside that profile fail before child records or handles are allocated.
    ThreadSvcTestExecutor restrictedExecutor;
    GuestNpdmThreadAffinity restrictedProfile{};
    restrictedProfile.coreMask = 0b0100u;
    restrictedProfile.idealCoreId = 2;
    restrictedProfile.minimumThreadPriority = 10;
    restrictedProfile.maximumThreadPriority = 30;
    restrictedProfile.mainThreadPriority = 20;
    assert(restrictedExecutor.configureGuestThreadProfile(restrictedProfile));
    auto invalidProfile = restrictedProfile;
    invalidProfile.mainThreadPriority = 31;
    ThreadSvcTestExecutor invalidProfileExecutor;
    assert(!invalidProfileExecutor.configureGuestThreadProfile(invalidProfile));
    assert(!restrictedExecutor.configureGuestThreadCoreAffinity(0b0001u, 2));
    assert(restrictedExecutor.initialize());
    GuestSvcDispatcher restrictedDispatcher;
    assert(registerGuestThreadSvcHandlers(
        restrictedDispatcher, restrictedExecutor, restrictedExecutor.memory()) ==
        GuestSvcDisposition::Handled);

    GuestSvcContext processIdealCore{};
    processIdealCore.threadId = 1;
    processIdealCore.x[0] = 0x2000;
    processIdealCore.x[1] = 0x1000;
    processIdealCore.x[2] = 0x1234;
    processIdealCore.x[3] = 0x3000;
    processIdealCore.x[4] = 10;
    processIdealCore.x[5] =
        static_cast<uint64_t>(static_cast<int64_t>(
            GuestThreadSvcAbi::IdealCoreUseProcessValue));
    result = restrictedDispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), processIdealCore);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(processIdealCore.x[0] == static_cast<uint32_t>(Result::Success));
    const uint32_t restrictedHandle = readU32(restrictedExecutor.memory(), 0x2000);
    uint64_t restrictedThreadId = 0;
    assert(restrictedExecutor.syncRuntime().threadIdForHandle(
        restrictedHandle, restrictedThreadId));
    ThreadSvcTestExecutor::ThreadRecord restrictedChild{};
    assert(restrictedExecutor.thread(restrictedThreadId, restrictedChild));
    assert(restrictedChild.idealCoreId == 2);

    const size_t restrictedThreadsBefore = restrictedExecutor.threadCount();
    const size_t restrictedHandlesBefore = restrictedExecutor.syncRuntime().handleCount();
    GuestSvcContext excludedCore{};
    excludedCore.threadId = 1;
    excludedCore.x[0] = 0x2004;
    excludedCore.x[1] = 0x1000;
    excludedCore.x[3] = 0x3000;
    excludedCore.x[4] = 10;
    excludedCore.x[5] = 0;
    result = restrictedDispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), excludedCore);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(excludedCore.x[0] == static_cast<uint32_t>(Result::InvalidCoreId));
    assert(restrictedExecutor.threadCount() == restrictedThreadsBefore);
    assert(restrictedExecutor.syncRuntime().handleCount() == restrictedHandlesBefore);

    GuestSvcContext priorityBelowMask{};
    priorityBelowMask.threadId = 1;
    priorityBelowMask.x[0] = 0x2004;
    priorityBelowMask.x[1] = 0x1000;
    priorityBelowMask.x[3] = 0x3000;
    priorityBelowMask.x[4] = 9;
    priorityBelowMask.x[5] = static_cast<uint64_t>(
        static_cast<int64_t>(GuestThreadSvcAbi::IdealCoreUseProcessValue));
    result = restrictedDispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), priorityBelowMask);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(priorityBelowMask.x[0] == static_cast<uint32_t>(Result::InvalidPriority));
    assert(restrictedExecutor.threadCount() == restrictedThreadsBefore);
    assert(restrictedExecutor.syncRuntime().handleCount() == restrictedHandlesBefore);

    GuestSvcContext priorityAboveMask{};
    priorityAboveMask.threadId = 1;
    priorityAboveMask.x[0] = 0x2004;
    priorityAboveMask.x[1] = 0x1000;
    priorityAboveMask.x[3] = 0x3000;
    priorityAboveMask.x[4] = 31;
    priorityAboveMask.x[5] = static_cast<uint64_t>(
        static_cast<int64_t>(GuestThreadSvcAbi::IdealCoreUseProcessValue));
    result = restrictedDispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), priorityAboveMask);
    assert(result.disposition == GuestSvcDisposition::Handled);
    assert(priorityAboveMask.x[0] == static_cast<uint32_t>(Result::InvalidPriority));
    assert(restrictedExecutor.threadCount() == restrictedThreadsBefore);
    assert(restrictedExecutor.syncRuntime().handleCount() == restrictedHandlesBefore);
    assert(restrictedExecutor.syncRuntime().closeHandle(restrictedHandle));

    return 0;
}
