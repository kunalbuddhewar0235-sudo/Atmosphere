#include "guest_svc_dispatch_guard_table.h"

#include <cassert>
#include <cstdint>

int main() {
    using peanuts::runtime::GuestSvcDispatchGuardTable;

    GuestSvcDispatchGuardTable table;
    assert(table.size() == 0);

    uint64_t pc = 0;
    assert(!table.lookup(0, pc));
    assert(!table.remember(0, 0x1000));
    assert(!table.erase(0));

    // Each live guest thread can retain one outstanding SVC replay guard.
    for (uint64_t id = 1; id <= GuestSvcDispatchGuardTable::Capacity; ++id) {
        assert(table.remember(id, 0x1000 + id * 4));
        assert(table.lookup(id, pc));
        assert(pc == 0x1000 + id * 4);
    }
    assert(table.size() == GuestSvcDispatchGuardTable::Capacity);
    assert(!table.remember(GuestSvcDispatchGuardTable::Capacity + 1, 0xDEAD));

    // Replacing a thread's guard does not consume a second slot.
    assert(table.remember(32, 0xABC0));
    assert(table.size() == GuestSvcDispatchGuardTable::Capacity);
    assert(table.lookup(32, pc) && pc == 0xABC0);

    // Removing a guard frees exactly one slot and allows another thread in.
    assert(table.erase(32));
    assert(!table.erase(32));
    assert(table.size() == GuestSvcDispatchGuardTable::Capacity - 1);
    assert(!table.lookup(32, pc));
    assert(table.remember(GuestSvcDispatchGuardTable::Capacity + 1, 0xBEEF));
    assert(table.size() == GuestSvcDispatchGuardTable::Capacity);
    assert(table.lookup(GuestSvcDispatchGuardTable::Capacity + 1, pc) &&
           pc == 0xBEEF);

    table.clear();
    assert(table.size() == 0);
    for (uint64_t id = 1; id <= GuestSvcDispatchGuardTable::Capacity; ++id)
        assert(!table.lookup(id, pc));
    return 0;
}
