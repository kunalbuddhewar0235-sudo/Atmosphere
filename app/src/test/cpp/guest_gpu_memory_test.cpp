#include "guest_gpu_memory.h"
#include <cassert>
#include <cstdint>
#include <iostream>
using peanuts::gpu::GuestGpuMemory;
using peanuts::gpu::MemoryAccess;

int main() {
    GuestGpuMemory memory(1024, 512);
    assert(memory.map(0x100000, 256, MemoryAccess::ReadWrite));
    assert(memory.regionCount() == 1 && memory.allocatedBytes() == 256);

    const uint32_t input[3] = {0x12345678u, 0xabcdef01u, 0x55aa55aau};
    assert(memory.write(0x100020, input, sizeof(input)));
    uint32_t output[3] = {};
    assert(memory.read(0x100020, output, sizeof(output)));
    assert(output[0] == input[0] && output[1] == input[1] && output[2] == input[2]);

    assert(memory.contains(0x100020, sizeof(input), MemoryAccess::Read));
    assert(!memory.map(0x100080, 32, MemoryAccess::ReadWrite));
    assert(memory.error() == "guestAddressOverlap");
    assert(!memory.read(0x200000, output, sizeof(output)));

    assert(memory.map(0x200000, 64, MemoryAccess::Read));
    assert(!memory.write(0x200000, input, sizeof(uint32_t)));
    assert(memory.error() == "guestMemoryWriteDenied");
    assert(!memory.map(UINT64_MAX - 3, 8, MemoryAccess::ReadWrite));
    assert(!memory.map(0x300000, 513, MemoryAccess::ReadWrite));

    assert(memory.unmap(0x100000));
    assert(memory.allocatedBytes() == 64);
    assert(!memory.unmap(0x100000));
    memory.clear();
    assert(memory.regionCount() == 0 && memory.allocatedBytes() == 0);
    std::cout << "Guest GPU memory tests: PASS (12 assertions groups)\\n";
}
