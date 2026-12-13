#include "guest_thread_id_allocator.h"

#include <cassert>
#include <cstdint>
#include <limits>

using peanuts::runtime::GuestThreadIdAllocator;

int main() {
    // The final two IDs are issued once, then exhaustion is permanent.
    GuestThreadIdAllocator nearEnd(std::numeric_limits<uint64_t>::max() - 1);
    uint64_t id = 99;
    assert(nearEnd.allocate(id));
    assert(id == std::numeric_limits<uint64_t>::max() - 1);
    assert(nearEnd.allocate(id));
    assert(id == std::numeric_limits<uint64_t>::max());
    assert(nearEnd.exhausted());
    id = 99;
    assert(!nearEnd.allocate(id));
    assert(id == 0);
    assert(!nearEnd.allocate(id));
    assert(id == 0);

    // Explicitly registered IDs advance the allocator without ever moving it
    // backwards, and observing UINT64_MAX also permanently exhausts it.
    GuestThreadIdAllocator observed;
    assert(observed.allocate(id) && id == 1);
    observed.observe(41);
    assert(observed.allocate(id) && id == 42);
    observed.observe(7);
    assert(observed.allocate(id) && id == 43);
    observed.observe(std::numeric_limits<uint64_t>::max());
    assert(observed.exhausted());
    assert(!observed.allocate(id) && id == 0);

    // Reset starts a new process-local ID namespace at one.
    observed.reset();
    assert(!observed.exhausted());
    assert(observed.allocate(id) && id == 1);
    return 0;
}
