#include "guest_svc_replay_guard_table.h"

#include <cassert>
#include <cstdint>

int main() {
    using peanuts::runtime::GuestSvcReplayGuardTable;
    GuestSvcReplayGuardTable guards;

    assert(guards.size() == 0);
    assert(!guards.contains(0));
    assert(!guards.matches(1, 0x1000));
    assert(!guards.authorize(0, 0x1000));

    // Cooperative-yield authorization is one-shot until runSlice consumes it.
    assert(guards.authorize(7, 0x1000));
    assert(guards.contains(7));
    assert(guards.matches(7, 0x1000));
    assert(!guards.matches(7, 0x1004));
    assert(!guards.authorize(7, 0x1004));
    assert(guards.size() == 1);

    // A handled SVC may replace the same thread's previous PC without
    // allocating another slot, while duplicate dispatch at the same PC is
    // still rejected by the executor's matches() check.
    assert(guards.set(7, 0x2000));
    assert(guards.size() == 1);
    assert(guards.matches(7, 0x2000));
    assert(!guards.matches(7, 0x1000));

    // The fixed table holds exactly the executor's 64-slot processor bound.
    for (uint64_t id = 1; id <= GuestSvcReplayGuardTable::kCapacity; ++id) {
        if (id == 7) continue;
        assert(guards.set(id, 0x10000 + id * 4));
    }
    assert(guards.size() == GuestSvcReplayGuardTable::kCapacity);
    assert(!guards.set(GuestSvcReplayGuardTable::kCapacity + 1, 0x3000));

    // Erasing one thread frees exactly one slot; stale IDs cannot consume it.
    assert(guards.erase(7));
    assert(!guards.contains(7));
    assert(!guards.erase(7));
    assert(guards.size() == GuestSvcReplayGuardTable::kCapacity - 1);
    assert(guards.set(GuestSvcReplayGuardTable::kCapacity + 1, 0x3000));
    assert(guards.size() == GuestSvcReplayGuardTable::kCapacity);

    guards.clear();
    assert(guards.size() == 0);
    for (uint64_t id = 1; id <= GuestSvcReplayGuardTable::kCapacity; ++id)
        assert(!guards.contains(id));
    return 0;
}
