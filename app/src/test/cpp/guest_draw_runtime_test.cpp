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

    // Allocation invalidation must be scoped to the owning title session,
    // not merely the numeric memory handle/generation reused by another title.
    auto titleA = first.identity;
    titleA.processNamespace = 0x1001;
    auto titleASameAllocation = titleA;
    titleASameAllocation.allocationOffset += 0x100;
    titleASameAllocation.size += 0x40;
    auto titleB = titleA;
    titleB.processNamespace = 0x1002;
    assert(titleA.sameAllocation(titleASameAllocation));
    assert(!titleA.sameAllocation(titleB));
    assert(titleA != titleB);
    auto synthetic = first.identity;
    auto syntheticSameAllocation = synthetic;
    syntheticSameAllocation.allocationOffset += 0x100;
    syntheticSameAllocation.size += 0x40;
    assert(synthetic.sameAllocation(syntheticSameAllocation));

    assert(!runtime.writeAllocation(77, 0x3fff, payload, sizeof(payload), error));
    assert(!runtime.snapshot(runtime.mappedGpuVa() + 0x3fff, sizeof(payload), first, error));
    assert(!runtime.writeAllocation(78, 0, payload, sizeof(payload), error));

    // Runtime-level serialization must keep resolve-plus-snapshot coherent
    // against concurrent guest allocation writes.
    std::array<uint8_t, 64> patternA{}, patternB{};
    patternA.fill(0xAA);
    patternB.fill(0x55);
    // Seed a complete valid pattern before releasing the reader. Otherwise
    // its first legal snapshot may observe the allocation's zero-filled bytes
    // before the writer gets scheduled, creating a false race failure.
    assert(runtime.writeAllocation(77, 0x100, patternA.data(),
                                  patternA.size(), error));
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

    // Reset races with active readers and writers. The runtime mutex makes
    // each operation linearize before reset (success with a coherent snapshot)
    // or after reset (clean unavailable/outside-mapping failure).
    {
        const uint64_t raceVa = runtime.mappedGpuVa() + 0x200;
        std::atomic<bool> raceStart{false};
        std::atomic<bool> raceFailure{false};
        std::atomic<uint32_t> successfulSnapshots{0};
        std::thread racingWriter([&] {
            std::string localError;
            std::array<uint8_t, 32> bytes{};
            for (int i = 0; i < 400; ++i) {
                bytes.fill(static_cast<uint8_t>(i & 0xFF));
                while (!raceStart.load(std::memory_order_acquire)) std::this_thread::yield();
                if (!runtime.writeAllocation(77, 0x200, bytes.data(), bytes.size(), localError)) {
                    // Reset may have linearized first; no partial write is allowed.
                    if (runtime.initialized()) raceFailure.store(true);
                    return;
                }
            }
        });
        std::thread racingReader([&] {
            while (!raceStart.load(std::memory_order_acquire)) std::this_thread::yield();
            for (int i = 0; i < 400; ++i) {
                peanuts::gpu::GuestGpuBufferSnapshot snapshot{};
                std::string localError;
                if (!runtime.snapshot(raceVa, 32, snapshot, localError)) {
                    if (runtime.initialized()) raceFailure.store(true);
                    return;
                }
                const uint8_t value = snapshot.bytes.front();
                if (!std::all_of(snapshot.bytes.begin(), snapshot.bytes.end(),
                                 [value](uint8_t byte) { return byte == value; })) {
                    raceFailure.store(true);
                    return;
                }
                ++successfulSnapshots;
            }
        });
        raceStart.store(true, std::memory_order_release);
        // Let both paths execute before the lifecycle transition.
        std::this_thread::yield();
        runtime.reset();
        racingWriter.join();
        racingReader.join();
        assert(!raceFailure.load());
        assert(!runtime.initialized());
        (void)successfulSnapshots;
    }

    const uint64_t oldGeneration = first.allocationGeneration;
    const auto oldIdentity = first.identity;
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
