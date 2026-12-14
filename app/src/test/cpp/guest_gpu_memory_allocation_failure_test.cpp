#include "guest_gpu_memory.h"

#include <atomic>
#include <cassert>
#include <cstddef>
#include <cstdlib>
#include <new>

namespace {
std::atomic<bool> failNextAllocation{false};
}

void* operator new(std::size_t size) {
    if (failNextAllocation.exchange(false, std::memory_order_acq_rel))
        throw std::bad_alloc();
    if (void* memory = std::malloc(size == 0 ? 1 : size)) return memory;
    throw std::bad_alloc();
}

void* operator new[](std::size_t size) {
    if (failNextAllocation.exchange(false, std::memory_order_acq_rel))
        throw std::bad_alloc();
    if (void* memory = std::malloc(size == 0 ? 1 : size)) return memory;
    throw std::bad_alloc();
}

void operator delete(void* memory) noexcept { std::free(memory); }
void operator delete[](void* memory) noexcept { std::free(memory); }
void operator delete(void* memory, std::size_t) noexcept { std::free(memory); }
void operator delete[](void* memory, std::size_t) noexcept { std::free(memory); }

int main() {
    peanuts::gpu::GuestGpuMemory memory(256);
    const uint8_t bytes[32] = {
        0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80,
        0x90, 0xA0, 0xB0, 0xC0, 0xD0, 0xE0, 0xF0, 0x01
    };

    failNextAllocation.store(true, std::memory_order_release);
    const auto failedRegion = memory.map(0x1000, bytes, sizeof(bytes));
    assert(!failedRegion.ok);
    assert(failedRegion.error == "outOfMemory");
    assert(memory.regionCount() == 0);
    assert(memory.mappedBytes() == 0);

    failNextAllocation.store(true, std::memory_order_release);
    const auto failedAllocation = memory.mapAllocation(77, bytes, sizeof(bytes));
    assert(!failedAllocation.ok);
    assert(failedAllocation.error == "outOfMemory");
    assert(failedAllocation.generation == 0);
    assert(memory.mappedBytes() == 0);

    // The failed candidate must not consume a generation or reserve bytes.
    const auto recovered = memory.mapAllocation(77, bytes, sizeof(bytes));
    assert(recovered.ok);
    assert(recovered.generation == 1);
    assert(recovered.bytes == sizeof(bytes));
    assert(memory.mappedBytes() == sizeof(bytes));
    assert(memory.unmapAllocation(77, recovered.generation).ok);
    assert(memory.mappedBytes() == 0);
    return 0;
}
