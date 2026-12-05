#include "guest_process_session.h"

#include <cassert>
#include <cstdint>
#include <memory>

class TestAddressSpace final : public peanuts::cpu::GuestAddressSpace {
public:
    bool read(uint64_t, uint8_t*, size_t) override { return false; }
    bool write(uint64_t, const uint8_t*, size_t) override { return false; }
    bool fetchCode(uint64_t, uint32_t&) override { return false; }
};

int main() {
    using Session = peanuts::runtime::GuestProcessSession;
    using CpuExit = peanuts::cpu::ExitKind;

    Session session;
    assert(session.state() == Session::State::Empty);
    assert(!session.create(nullptr));
    assert(session.create(std::make_unique<TestAddressSpace>()));
    assert(session.hasAddressSpace());
    assert(!session.finishLoading());
    assert(session.beginLoading());
    assert(!session.addThread(1, {}));
    assert(session.finishLoading());

    peanuts::cpu::A64ThreadState initial{};
    initial.pc = 0x1000;
    assert(session.addThread(1, initial));
    assert(!session.addThread(1, initial));
    assert(!session.startThread(2));
    assert(session.startThread(1));
    assert(session.state() == Session::State::Running);

    auto updated = initial;
    updated.pc = 0x1004;
    peanuts::cpu::ExitRecord slice{};
    slice.kind = CpuExit::SliceBudgetExhausted;
    slice.guestPc = updated.pc;
    assert(session.saveThreadExit(1, updated, slice));
    assert(session.state() == Session::State::Ready);

    assert(session.startThread(1));
    peanuts::cpu::ExitRecord fault{};
    fault.kind = CpuExit::MemoryFault;
    fault.guestPc = updated.pc;
    fault.faultAddress = 0xDEAD;
    assert(session.saveThreadExit(1, updated, fault));
    assert(session.state() == Session::State::Faulted);
    Session::ThreadRecord snapshot{};
    assert(session.thread(1, snapshot));
    assert(snapshot.state == Session::ThreadState::Faulted);
    assert(snapshot.lastExit.faultAddress == 0xDEAD);

    assert(session.requestStop());
    assert(session.state() == Session::State::Stopped);
    session.reset();
    assert(session.state() == Session::State::Empty);
    assert(!session.hasAddressSpace());
    assert(session.threadCount() == 0);
    return 0;
}
