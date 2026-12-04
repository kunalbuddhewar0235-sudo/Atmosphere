#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <limits>

using namespace peanuts::cpu;

int main() {
    constexpr auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    constexpr auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    MappedGuestAddressSpace memory(32);
    MappedGuestAddressSpace isolated(32);

    const std::array<uint8_t, 8> initial{{0x1f, 0x20, 0x03, 0xd5, 4, 3, 2, 1}};
    assert(memory.map(0x1000, initial.size(), rx, initial.data()));
    assert(!memory.map(0x1004, 4, rw)); // overlap
    assert(!memory.map(0x0fff, 2, rw)); // overlap from preceding range
    assert(!memory.map(0x2000, 33, rw)); // budget
    assert(!memory.map(std::numeric_limits<uint64_t>::max() - 1, 4, rw));
    assert(memory.mappedBytes() == 8 && memory.mappingCount() == 1);

    uint32_t instruction = 0;
    assert(memory.fetchCode(0x1000, instruction));
    assert(instruction == 0xd503201f);
    assert(!memory.write(0x1000, initial.data(), 1)); // RX is not writable
    uint8_t byte = 0;
    assert(memory.read(0x1000, &byte, 1) && byte == 0x1f);
    assert(!memory.read(0x1008, &byte, 1)); // unmapped
    assert(!memory.fetchCode(0x1008, instruction));

    assert(memory.protect(0x1000, rw));
    const uint8_t replacement = 0xaa;
    assert(memory.write(0x1000, &replacement, 1));
    assert(!memory.fetchCode(0x1000, instruction)); // no execute permission
    assert(memory.protect(0x1000, rx));
    assert(memory.fetchCode(0x1000, instruction));
    assert((instruction & 0xffu) == 0xaau);

    // Adjacent mappings may satisfy a single access; gaps and permissions may not.
    assert(memory.map(0x1008, 4, rw));
    std::array<uint8_t, 4> across{{9, 8, 7, 6}};
    assert(memory.write(0x1006, across.data(), across.size()) == false);
    assert(memory.protect(0x1000, rw));
    assert(memory.write(0x1006, across.data(), across.size()));
    std::array<uint8_t, 4> readback{};
    assert(memory.read(0x1006, readback.data(), readback.size()));
    assert(readback == across);

    assert(!isolated.read(0x1000, &byte, 1)); // process isolation by instance
    assert(memory.unmap(0x1008));
    assert(!memory.read(0x1006, readback.data(), readback.size())); // no partial read
    assert(memory.mappedBytes() == 8);
    memory.clear();
    assert(memory.mappedBytes() == 0 && memory.mappingCount() == 0);
    assert(!memory.unmap(0x1000));
    return 0;
}
