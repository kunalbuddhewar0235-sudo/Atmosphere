#include "guest_process_session.h"

#include <cassert>
#include <cstdint>
#include <memory>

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

int main() {
    using Session = peanuts::runtime::GuestProcessSession;
    using CpuExit = peanuts::cpu::ExitKind;

    Session session;
    assert(session.state() == Session::State::Empty);
    const uint64_t emptyGeneration = session.lifecycleGeneration();
    assert(!session.create(nullptr));
    assert(session.lifecycleGeneration() == emptyGeneration);
    assert(session.create(std::make_unique<TestAddressSpace>()));
    const uint64_t firstGeneration = session.lifecycleGeneration();
    assert(firstGeneration != emptyGeneration);
    assert(session.hasAddressSpace());
    assert(!session.finishLoading());
    assert(session.beginLoading());
    assert(!session.addThread(1, {}));
    assert(session.finishLoading());

    peanuts::cpu::A64ThreadState initial{};
    initial.pc = 0x1000;
    assert(session.addThread(1, initial));
    assert(session.addThread(2, initial));
    assert(!session.addThread(1, initial));
    assert(!session.startThread(3));
    assert(session.startThread(1));
    assert(session.state() == Session::State::Running);
    assert(!session.startThread(2)); // only one execution owner at a time

    // A wakeup only makes the blocked thread runnable. Execution ownership
    // is acquired later, when the executor selects it through startThread().
    assert(session.blockThread(1));
    assert(session.state() == Session::State::Ready);
    Session::ThreadRecord snapshot{};
    assert(session.thread(1, snapshot));
    assert(snapshot.state == Session::ThreadState::Blocked);
    assert(session.resumeThread(1));
    assert(session.state() == Session::State::Ready);
    assert(session.thread(1, snapshot));
    assert(snapshot.state == Session::ThreadState::Ready);
    assert(session.startThread(1));
    assert(session.state() == Session::State::Running);

    auto updated = initial;
    updated.pc = 0x1004;
    peanuts::cpu::ExitRecord slice{};
    slice.kind = CpuExit::SliceBudgetExhausted;
    slice.guestPc = updated.pc;
    assert(session.saveThreadExit(1, updated, slice));
    assert(session.state() == Session::State::Ready);

    // Stop from Ready cancels remaining Ready/Blocked threads cleanly.
    assert(session.requestStop());
    assert(session.state() == Session::State::Stopped);
    assert(session.thread(2, snapshot));
    assert(snapshot.state == Session::ThreadState::Exited);
    assert(!session.startThread(2));
    // Initialized guest children remain dormant until StartThread; process
    // stop must nevertheless retire them rather than leave them live.
    session.reset();
    assert(session.create(std::make_unique<TestAddressSpace>()));
    assert(session.beginLoading() && session.finishLoading());
    assert(session.addThread(80, initial, Session::ThreadState::Initialized, 20, 0));
    assert(session.liveThreadCount() == 1);
    assert(!session.startThread(80));
    assert(session.startCreatedThread(80));
    assert(!session.startCreatedThread(80));
    assert(session.thread(80, snapshot));
    assert(snapshot.state == Session::ThreadState::Ready);
    assert(snapshot.priority == 20 && snapshot.idealCoreId == 0);
    assert(session.addThread(81, initial, Session::ThreadState::Initialized));
    assert(session.requestStop());
    assert(session.state() == Session::State::Stopped);
    assert(session.thread(81, snapshot));
    assert(snapshot.state == Session::ThreadState::Exited);
    assert(session.liveThreadCount() == 0);

    session.reset();

    // A stop requested during execution waits for the running thread to exit.
    assert(session.create(std::make_unique<TestAddressSpace>()));
    assert(session.beginLoading());
    assert(session.finishLoading());
    assert(session.addThread(7, initial));
    assert(session.startThread(7));
    assert(session.requestStop());
    assert(session.state() == Session::State::Stopping);
    assert(!session.confirmStopped());
    peanuts::cpu::ExitRecord stopExit{};
    stopExit.kind = CpuExit::SliceBudgetExhausted;
    stopExit.guestPc = updated.pc;
    assert(session.saveThreadExit(7, updated, stopExit));
    assert(session.state() == Session::State::Stopped);
    assert(session.confirmStopped() == false);

    // Fault state is preserved; it cannot be converted into clean shutdown.
    session.reset();
    assert(session.create(std::make_unique<TestAddressSpace>()));
    assert(session.beginLoading());
    assert(session.finishLoading());
    assert(session.addThread(9, initial));
    assert(session.startThread(9));
    peanuts::cpu::ExitRecord fault{};
    fault.kind = CpuExit::MemoryFault;
    fault.guestPc = updated.pc;
    fault.faultAddress = 0xDEAD;
    assert(session.saveThreadExit(9, updated, fault));
    assert(session.state() == Session::State::Faulted);
    assert(!session.requestStop());
    assert(session.thread(9, snapshot));
    assert(snapshot.state == Session::ThreadState::Faulted);
    assert(snapshot.lastExit.faultAddress == 0xDEAD);

    // An unclassified backend halt is terminal, never a clean yield/stop.
    session.reset();
    assert(session.create(std::make_unique<TestAddressSpace>()));
    assert(session.beginLoading());
    assert(session.finishLoading());
    assert(session.addThread(10, initial));
    assert(session.startThread(10));
    peanuts::cpu::ExitRecord unexpected{};
    unexpected.kind = CpuExit::UnexpectedHalt;
    unexpected.guestPc = 0x1000;
    assert(session.saveThreadExit(10, initial, unexpected));
    assert(session.state() == Session::State::Faulted);
    assert(session.thread(10, snapshot));
    assert(snapshot.state == Session::ThreadState::Faulted);
    assert(snapshot.lastExit.kind == CpuExit::UnexpectedHalt);

    session.reset();

    // A verified service can block a quiescent Ready thread while preserving
    // the post-SVC context and service exit record until explicit resume.
    assert(session.create(std::make_unique<TestAddressSpace>()));
    assert(session.beginLoading());
    assert(session.finishLoading());
    assert(session.addThread(12, initial));
    auto blockedContext = initial;
    blockedContext.pc = 0x2004;
    blockedContext.x[0] = 0xBEEF;
    peanuts::cpu::ExitRecord waitExit{};
    waitExit.kind = CpuExit::SupervisorCall;
    waitExit.svcNumber = 0x14;
    waitExit.guestPc = blockedContext.pc;
    assert(session.blockReadyThread(12, blockedContext, waitExit));
    assert(session.state() == Session::State::Ready);
    assert(session.thread(12, snapshot));
    assert(snapshot.state == Session::ThreadState::Blocked);
    assert(snapshot.context.pc == blockedContext.pc && snapshot.context.x[0] == 0xBEEF);
    assert(snapshot.lastExit.svcNumber == 0x14);
    assert(!session.blockReadyThread(12, blockedContext, waitExit));
    assert(session.resumeThread(12));
    assert(!session.resumeThread(12));
    assert(session.thread(12, snapshot));
    assert(snapshot.state == Session::ThreadState::Ready);
    assert(snapshot.context.pc == blockedContext.pc && snapshot.context.x[0] == 0xBEEF);

    session.reset();

    // A wakeup only makes a thread Ready. A stop before scheduler selection
    // must stop immediately; it must not claim an in-flight execution owner.
    assert(session.create(std::make_unique<TestAddressSpace>()));
    assert(session.beginLoading());
    assert(session.finishLoading());
    assert(session.addThread(11, initial));
    assert(session.startThread(11));
    assert(session.blockThread(11));
    assert(session.state() == Session::State::Ready);
    assert(session.resumeThread(11));
    assert(session.thread(11, snapshot));
    assert(snapshot.state == Session::ThreadState::Ready);
    assert(session.requestStop());
    assert(session.state() == Session::State::Stopped);
    assert(session.thread(11, snapshot));
    assert(snapshot.state == Session::ThreadState::Exited);
    assert(!session.startThread(11));

    session.reset();

    // Reaping is allowed only for Exited records in a live Ready process.
    // It removes bookkeeping without changing the process or resurrecting it.
    assert(session.create(std::make_unique<TestAddressSpace>()));
    assert(session.beginLoading() && session.finishLoading());
    assert(session.addThread(100, initial));
    assert(session.startThread(100));
    peanuts::cpu::ExitRecord explicitStop{};
    explicitStop.kind = CpuExit::ExplicitStop;
    explicitStop.guestPc = initial.pc;
    assert(session.saveThreadExit(100, initial, explicitStop));
    assert(session.state() == Session::State::Ready);
    assert(session.threadCount() == 1 && session.liveThreadCount() == 0);
    assert(session.removeExitedThread(100));
    assert(!session.removeExitedThread(100));
    assert(!session.thread(100, snapshot));
    assert(session.threadCount() == 0 && session.liveThreadCount() == 0);
    assert(session.state() == Session::State::Ready);

    const uint64_t beforeFinalReset = session.lifecycleGeneration();
    session.reset();
    assert(session.lifecycleGeneration() != beforeFinalReset);
    assert(session.state() == Session::State::Empty);
    assert(!session.hasAddressSpace());
    assert(session.threadCount() == 0);
    return 0;
}
