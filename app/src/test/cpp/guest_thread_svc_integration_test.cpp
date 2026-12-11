#include "guest_process_scheduler.h"
#include "guest_thread_svc_handlers.h"
#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <memory>
#include <vector>

using namespace peanuts::cpu;
using namespace peanuts::runtime;

class ThreadSvcTestExecutor {
public:
    using Session = GuestProcessSession;
    using ThreadRecord = Session::ThreadRecord;
    enum class GuestThreadStartResult : uint8_t { Started, InvalidHandle, InvalidState };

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

    bool hasGuestThreadCapacity() const { return true; }

    bool createGuestThread(uint64_t creatorId, uint64_t entry,
                           uint64_t argument, uint64_t stackPointer,
                           int32_t priority, int32_t coreId,
                           uint64_t& outId,
                           GuestProcessSyncRuntime::Handle& outHandle) {
        ThreadRecord creator{};
        if (!session_.thread(creatorId, creator) ||
            creator.state != Session::ThreadState::Ready) return false;
        A64ThreadState context{};
        context.pc = entry;
        context.sp = stackPointer;
        context.x[0] = argument;
        context.fpcr = creator.context.fpcr;
        context.fpsr = creator.context.fpsr;
        const uint64_t id = nextId_++;
        if (!session_.addThread(id, context, Session::ThreadState::Initialized,
                                priority, coreId)) return false;
        if (!syncRuntime_.registerThread(id, outHandle)) {
            assert(session_.removeInitializedThread(id));
            return false;
        }
        outId = id;
        return true;
    }

    bool discardUnstartedGuestThread(uint64_t id,
                                     GuestProcessSyncRuntime::Handle handle) {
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
    GuestSvcContext badPointer{};
    badPointer.x[0] = 0x9000;
    badPointer.x[1] = 0x1000;
    badPointer.x[3] = 0x3000;
    badPointer.x[4] = 10;
    badPointer.x[5] = 0;
    result = dispatcher.dispatch(
        static_cast<uint32_t>(HorizonThreadSvcId::CreateThread), badPointer);
    assert(badPointer.x[0] == static_cast<uint32_t>(Result::InvalidPointer));
    assert(executor.syncRuntime().handleCount() == before);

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

    return 0;
}
