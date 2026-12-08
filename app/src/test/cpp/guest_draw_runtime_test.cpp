#include "guest_draw_runtime.h"
#include <cassert>
#include <cstdint>
#include <string>
#include <array>
#include <atomic>
#include <thread>
#include <algorithm>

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
    assert(first.identity.valid());
    assert(first.identity.memoryHandle == 77);
    assert(first.identity.allocationGeneration == first.allocationGeneration);
    assert(first.identity.allocationOffset == 0x80);
    assert(first.identity.size == sizeof(payload));

    assert(!runtime.writeAllocation(77, 0x3fff, payload, sizeof(payload), error));
    assert(!runtime.snapshot(runtime.mappedGpuVa() + 0x3fff, sizeof(payload), first, error));
    assert(!runtime.writeAllocation(78, 0, payload, sizeof(payload), error));

    // Runtime-level serialization must keep resolve-plus-snapshot coherent
    // against concurrent guest allocation writes.
    std::array<uint8_t, 64> patternA{}, patternB{};
    patternA.fill(0xAA);
    patternB.fill(0x55);
    std::atomic<bool> start{false};
    std::atomic<bool> failed{false};
    std::thread writer([&] {
        std::string localError;
        while (!start.load(std::memory_order_acquire)) std::this_thread::yield();
        for (int i = 0; i < 500; ++i) {
            const auto& value = (i & 1) ? patternA : patternB;
            if (!runtime.writeAllocation(77, 0x100, value.data(), value.size(), localError)) {
                failed.store(true, std::memory_order_relaxed);
                break;
            }
        }
    });
    std::thread reader([&] {
        while (!start.load(std::memory_order_acquire)) std::this_thread::yield();
        for (int i = 0; i < 500; ++i) {
            peanuts::gpu::GuestGpuBufferSnapshot snapshot{};
            std::string localError;
            if (!runtime.snapshot(runtime.mappedGpuVa() + 0x100,
                                  patternA.size(), snapshot, localError) ||
                snapshot.bytes.size() != patternA.size()) {
                failed.store(true, std::memory_order_relaxed);
                break;
            }
            const uint8_t firstByte = snapshot.bytes.front();
            if ((firstByte != 0xAA && firstByte != 0x55) ||
                !std::all_of(snapshot.bytes.begin(), snapshot.bytes.end(),
                    [firstByte](uint8_t byte) { return byte == firstByte; })) {
                failed.store(true, std::memory_order_relaxed);
                break;
            }
        }
    });
    start.store(true, std::memory_order_release);
    writer.join();
    reader.join();
    assert(!failed.load());

    const uint64_t oldGeneration = first.allocationGeneration;
    const auto oldIdentity = first.identity;
    runtime.reset();
    assert(!runtime.initialized());
    assert(runtime.mappedGpuVa() == 0);
    assert(runtime.initialize(0x20000000, 0x1000, 4, 77, 0x4000, 0x4000, error));
    peanuts::gpu::GuestGpuBufferSnapshot second{};
    assert(runtime.snapshot(runtime.mappedGpuVa() + 0x80, sizeof(payload), second, error));
    assert(second.allocationGeneration > oldGeneration);
    assert(second.identity.valid());
    assert(second.identity != oldIdentity);
    assert(second.identity.memoryHandle == oldIdentity.memoryHandle);
    assert(second.identity.allocationOffset == oldIdentity.allocationOffset);
    assert(second.identity.size == oldIdentity.size);
    runtime.reset();
    return 0;
}
