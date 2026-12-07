#include "guest_processor_slot_pool.h"
#include <cassert>
#include <cstddef>

int main() {
    peanuts::runtime::GuestProcessorSlotPool pool(4);
    size_t id = 99;
    assert(pool.acquire(id) && id == 0);
    assert(pool.acquire(id) && id == 1);
    assert(pool.acquire(id) && id == 2);
    assert(pool.acquire(id) && id == 3);
    assert(pool.inUse() == 4);
    assert(!pool.acquire(id));

    // Exhaust the monotonically issued IDs, then prove a released slot remains
    // allocatable even though the next-ID counter is already at capacity.
    assert(pool.release(1));
    assert(pool.inUse() == 3);
    // A second release while the slot is already free must be rejected.
    assert(!pool.release(1));
    assert(pool.acquire(id) && id == 1);
    assert(pool.inUse() == 4);
    assert(!pool.acquire(id));

    assert(pool.release(3));
    assert(pool.release(0));
    assert(pool.release(2));
    assert(pool.release(1));
    assert(pool.inUse() == 0);

    pool.reset();
    assert(pool.inUse() == 0);
    assert(pool.acquire(id) && id == 0);
    return 0;
}
