#include "guest_draw_runtime.h"
#include <cassert>
#include <cstdint>
#include <string>

int main() {
    peanuts::runtime::GuestDrawRuntime runtime;
    std::string error;
    assert(runtime.initialize(0x20000000, 0x1000, 4, 77, 0x4000, 0x4000, error));
    assert(runtime.initialized());
    const uint8_t payload[4] = {0x11, 0x22, 0x33, 0x44};
    assert(runtime.writeAllocation(77, 0x80, payload, sizeof(payload), error));

    peanuts::gpu::GuestGpuBufferSnapshot first{};
    assert(runtime.snapshot(runtime.mappedGpuVa() + 0x80, sizeof(payload), first, error));
    assert(first.bytes.size() == sizeof(payload));
    assert(first.bytes[0] == 0x11 && first.bytes[3] == 0x44);
    assert(first.memoryHandle == 77 && first.allocationGeneration != 0);

    assert(!runtime.writeAllocation(77, 0x3fff, payload, sizeof(payload), error));
    assert(!runtime.snapshot(runtime.mappedGpuVa() + 0x3fff, sizeof(payload), first, error));
    assert(!runtime.writeAllocation(78, 0, payload, sizeof(payload), error));

    const uint64_t oldGeneration = first.allocationGeneration;
    runtime.reset();
    assert(!runtime.initialized());
    assert(runtime.mappedGpuVa() == 0);
    assert(runtime.initialize(0x20000000, 0x1000, 4, 77, 0x4000, 0x4000, error));
    peanuts::gpu::GuestGpuBufferSnapshot second{};
    assert(runtime.snapshot(runtime.mappedGpuVa() + 0x80, sizeof(payload), second, error));
    assert(second.allocationGeneration > oldGeneration);
    assert(second.cacheKey != first.cacheKey);
    runtime.reset();
    return 0;
}
