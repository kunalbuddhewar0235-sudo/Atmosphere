#include "guest_cpu_adapter_contract.h"

#include <cassert>
#include <cstdint>
#include <limits>

using peanuts::cpu::A64ThreadState;
using peanuts::cpu::ExitKind;
using peanuts::cpu::ExitRecord;
using peanuts::cpu::SliceBudget;

int main() {
    SliceBudget budget;
    assert(!budget.begin(0));
    assert(budget.begin(100));
    assert(!budget.begin(1));
    assert(budget.remaining() == 100);
    assert(budget.add(25));
    assert(budget.consumed() == 25);
    assert(budget.remaining() == 75);
    assert(budget.add(75));
    assert(budget.remaining() == 0);
    assert(!budget.add(1));
    assert(budget.consumed() == 100);
    budget.end();
    assert(!budget.active());
    assert(!budget.add(1));

    assert(budget.begin(std::numeric_limits<uint64_t>::max()));
    assert(budget.add(std::numeric_limits<uint64_t>::max() - 1));
    assert(budget.remaining() == 1);
    assert(!budget.add(2)); // saturates without unsigned overflow
    assert(budget.consumed() == std::numeric_limits<uint64_t>::max());
    budget.end();

    A64ThreadState first{};
    first.pc = 0x710000;
    first.sp = 0x7fff0000;
    first.pstate = 0x3c5;
    first.tpidrEl0 = 0x1234;
    first.x[0] = 0xfeedface;
    first.q[31][1] = 0xabcdef0123456789ULL;

    A64ThreadState second{};
    second.pc = 0x820000;
    second.x[0] = 0x55;

    // Distinct value-owned contexts cannot alias each other's registers.
    assert(first.pc != second.pc);
    assert(first.x[0] != second.x[0]);
    assert(first.q[31][1] != second.q[31][1]);

    ExitRecord exit{};
    assert(exit.kind == ExitKind::None);
    exit.kind = ExitKind::SupervisorCall;
    exit.guestPc = first.pc;
    exit.svcNumber = 0x42;
    assert(exit.kind == ExitKind::SupervisorCall);
    assert(exit.guestPc == 0x710000 && exit.svcNumber == 0x42);

    exit = {};
    exit.kind = ExitKind::MemoryFault;
    exit.faultAddress = 0xdead0000;
    assert(exit.kind == ExitKind::MemoryFault);
    assert(exit.faultAddress == 0xdead0000);

    return 0;
}
