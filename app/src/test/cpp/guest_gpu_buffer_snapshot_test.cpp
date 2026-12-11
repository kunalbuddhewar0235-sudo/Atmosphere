#include "guest_gpu_buffer_snapshot.h"
#include "guest_gpu_memory.h"
#include <cassert>
#include <algorithm>
#include <atomic>
#include <map>
#include <mutex>
#include <thread>
#include <cstdint>
#include <iostream>
#include <vector>
#include <memory>

using namespace peanuts::gpu;

int main() {
    TegraGpuAddressSpace addressSpace;
    assert(addressSpace.addVaRegion(0x20000000, 0x1000, 8));
    assert(addressSpace.registerMemory(31, 0x4000, 1));
    uint64_t va = 0;
    assert(addressSpace.allocateSpace(4, 0x1000, 0x1000, va));
    assert(addressSpace.mapBufferAt(31, 0x400, 0x2000, va));

    GuestGpuMemory memory;
    std::vector<uint8_t> backing(0x4000, 0);
    for (size_t i = 0; i < 64; ++i) backing[0x440 + i] = static_cast<uint8_t>(i ^ 0x5a);
    const auto firstAllocation = memory.mapAllocation(31, backing.data(), backing.size());
    assert(firstAllocation.ok && firstAllocation.generation != 0);
    TegraGpuBufferValidation validation(addressSpace, &memory);

    GuestGpuBufferSnapshot first{};
    std::string error;
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64, first, error));
    assert(first.memoryHandle == 31);
    assert(first.allocationGeneration == firstAllocation.generation);
    assert(first.allocationOffset == 0x440);
    assert(first.bytes.size() == 64);
    assert(first.bytes[0] == static_cast<uint8_t>(0x5a));
    assert(first.bytes[63] == static_cast<uint8_t>(63 ^ 0x5a));
    assert(first.identity.valid());
    assert(first.identity.memoryHandle == 31);
    assert(first.identity.allocationGeneration == firstAllocation.generation);
    assert(first.identity.allocationOffset == 0x440);
    assert(first.identity.size == 64);
    assert(first.identity.allocationGeneration == 1);
    assert(first.contentRevision == firstAllocation.contentRevision);

    const uint8_t updatedByte = 0xC3;
    const auto writeReport = memory.writeAllocation(31, 0x440, &updatedByte, 1);
    assert(writeReport.ok);
    assert(writeReport.generation == first.allocationGeneration);
    assert(writeReport.contentRevision > first.contentRevision);
    GuestGpuBufferSnapshot updatedContents{};
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64,
                                     updatedContents, error));
    assert(updatedContents.identity == first.identity);
    assert(updatedContents.allocationGeneration == first.allocationGeneration);
    assert(updatedContents.contentRevision == writeReport.contentRevision);
    assert(updatedContents.bytes[0] == updatedByte);
    assert(first.bytes[0] == static_cast<uint8_t>(0x5a));

    GuestGpuBufferSnapshot sameRange{};
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64, sameRange, error));
    assert(first.identity == sameRange.identity);

    GuestGpuBufferSnapshot differentRange{};
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x80, 64, differentRange, error));
    assert(first.identity != differentRange.identity);

    assert(memory.unmapAllocation(31).ok);
    std::vector<uint8_t> replacement(0x4000, 0xA5);
    const auto replacementAllocation = memory.mapAllocation(31, replacement.data(), replacement.size());
    assert(replacementAllocation.ok);
    assert(replacementAllocation.generation != firstAllocation.generation);
    GuestGpuBufferSnapshot replacementSnapshot{};
    // A stale GPU mapping must not silently bind to a recycled handle.
    assert(!snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64,
                                      replacementSnapshot, error));
    assert(error.find("guestGpuSnapshotReadFailed:guestGpuAllocationGenerationMismatch") == 0);
    assert(addressSpace.unmapBuffer(va));
    assert(addressSpace.unregisterMemory(31));
    assert(addressSpace.registerMemory(31, 0x4000, replacementAllocation.generation));
    assert(addressSpace.mapBufferAt(31, 0x400, 0x2000, va));
    assert(snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64,
                                     replacementSnapshot, error));
    assert(replacementSnapshot.allocationGeneration == replacementAllocation.generation);
    assert(replacementSnapshot.identity != first.identity);
    assert(replacementSnapshot.bytes[0] == 0xA5);
    assert(first.bytes[0] == static_cast<uint8_t>(0x5a));

    GuestGpuBufferSnapshot unchanged{};
    assert(!snapshotMappedGuestBuffer(addressSpace, validation, va + 0x1ff0, 32, unchanged, error));
    assert(error == "guestGpuSnapshotUnmappedOrCrossMapping");
    assert(!snapshotMappedGuestBuffer(addressSpace, validation, va, 0, unchanged, error));
    assert(error == "emptyGuestGpuSnapshot");

    GuestGpuMemory missingMemory;
    TegraGpuBufferValidation missingValidation(addressSpace, &missingMemory);
    assert(!snapshotMappedGuestBuffer(addressSpace, missingValidation, va + 0x40, 64, unchanged, error));
    assert(error.find("guestGpuSnapshotReadFailed:guestGpuAllocationNotFound") == 0);

    assert(memory.unmapAllocation(31).ok);
    assert(!snapshotMappedGuestBuffer(addressSpace, validation, va + 0x40, 64, unchanged, error));
    assert(error.find("guestGpuSnapshotReadFailed:guestGpuAllocationNotFound") == 0);

    // Concurrent unmap/remap and snapshot ingestion. A successful snapshot
    // must identify and contain bytes from the same resolved allocation. An
    // unmapped interval is a clean snapshot failure, not a partial result.
    {
        TegraGpuAddressSpace concurrentSpace;
        GuestGpuMemory concurrentMemory;
        assert(concurrentSpace.addVaRegion(0x50000000, 0x1000, 4));
        std::vector<uint8_t> bytesA(0x1000, 0x31);
        std::vector<uint8_t> bytesB(0x1000, 0x72);
        const auto allocationA = concurrentMemory.mapAllocation(41, bytesA.data(), bytesA.size());
        const auto allocationB = concurrentMemory.mapAllocation(42, bytesB.data(), bytesB.size());
        assert(allocationA.ok && allocationB.ok);
        assert(concurrentSpace.registerMemory(41, bytesA.size(), allocationA.generation));
        assert(concurrentSpace.registerMemory(42, bytesB.size(), allocationB.generation));
        uint64_t concurrentVa = 0;
        assert(concurrentSpace.allocateSpace(1, 0x1000, 0x1000, concurrentVa));
        assert(concurrentSpace.mapBufferAt(41, 0, 0x1000, concurrentVa));
        TegraGpuBufferValidation concurrentValidation(concurrentSpace, &concurrentMemory);
        std::atomic<bool> start{false};
        std::atomic<bool> failed{false};
        std::atomic<uint32_t> successfulSnapshots{0};
        std::thread snapshotReader([&] {
            while (!start.load(std::memory_order_acquire)) std::this_thread::yield();
            for (size_t i = 0; i < 4000; ++i) {
                GuestGpuBufferSnapshot observed{};
                std::string snapshotError;
                if (!snapshotMappedGuestBuffer(concurrentSpace, concurrentValidation,
                                               concurrentVa, 64, observed, snapshotError)) {
                    if (snapshotError != "guestGpuSnapshotUnmappedOrCrossMapping")
                        failed.store(true, std::memory_order_relaxed);
                    continue;
                }
                const uint8_t expected = observed.memoryHandle == 41 ? 0x31 :
                                         observed.memoryHandle == 42 ? 0x72 : 0;
                if (expected == 0 ||
                    observed.allocationGeneration !=
                        (observed.memoryHandle == 41 ? allocationA.generation : allocationB.generation) ||
                    !std::all_of(observed.bytes.begin(), observed.bytes.end(),
                        [expected](uint8_t byte) { return byte == expected; })) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
                ++successfulSnapshots;
            }
        });
        std::thread mappingWriter([&] {
            start.store(true, std::memory_order_release);
            for (size_t i = 0; i < 1500; ++i) {
                if (!concurrentSpace.unmapBuffer(concurrentVa)) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
                const uint32_t nextHandle = (i & 1) ? 41 : 42;
                if (!concurrentSpace.mapBufferAt(nextHandle, 0, 0x1000, concurrentVa)) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
            }
        });
        snapshotReader.join();
        mappingWriter.join();
        assert(!failed.load());
        assert(successfulSnapshots.load() > 0);
        assert(concurrentSpace.mappingCount() == 1);
    }

    // Stress the cross-object lifetime boundary: mapping metadata and the
    // backing allocation are retired/recreated in a strict order. A snapshot
    // may observe the old generation, the new generation, or a clean failure,
    // but must never read replacement bytes through a stale mapping.
    {
        TegraGpuAddressSpace lifecycleSpace;
        GuestGpuMemory lifecycleMemory;
        assert(lifecycleSpace.addVaRegion(0x60000000, 0x1000, 1));
        std::vector<uint8_t> oldBytes(0x1000, 0x26);
        std::vector<uint8_t> newBytes(0x1000, 0xD6);
        const auto initial = lifecycleMemory.mapAllocation(51, oldBytes.data(), oldBytes.size());
        assert(initial.ok);
        assert(lifecycleSpace.registerMemory(51, oldBytes.size(), initial.generation));
        uint64_t lifecycleVa = 0;
        assert(lifecycleSpace.allocateSpace(1, 0x1000, 0x1000, lifecycleVa));
        assert(lifecycleSpace.mapBufferAt(51, 0, 0x1000, lifecycleVa));
        TegraGpuBufferValidation lifecycleValidation(lifecycleSpace, &lifecycleMemory);
        std::atomic<bool> lifecycleStart{false};
        std::atomic<bool> lifecycleFailed{false};
        std::atomic<uint32_t> lifecycleReads{0};
        // Keep the pattern associated with every generation that was ever
        // published. The reader may validly finish an old allocation lease
        // after the writer has already retired that generation.
        std::mutex generationPatternsMutex;
        std::map<uint64_t, uint8_t> generationPatterns{{initial.generation, 0x26}};
        std::thread lifecycleReader([&] {
            while (!lifecycleStart.load(std::memory_order_acquire)) std::this_thread::yield();
            for (int i = 0; i < 3000; ++i) {
                GuestGpuBufferSnapshot sample{};
                std::string sampleError;
                if (!snapshotMappedGuestBuffer(lifecycleSpace, lifecycleValidation,
                                               lifecycleVa, 64, sample, sampleError)) {
                    const bool expectedFailure =
                        sampleError == "guestGpuSnapshotUnmappedOrCrossMapping" ||
                        sampleError == "guestGpuSnapshotReadFailed:guestGpuAllocationNotFound" ||
                        sampleError == "guestGpuSnapshotReadFailed:guestGpuAllocationGenerationMismatch";
                    if (!expectedFailure) lifecycleFailed.store(true, std::memory_order_relaxed);
                    continue;
                }
                uint8_t expected = 0;
                {
                    std::lock_guard<std::mutex> lock(generationPatternsMutex);
                    const auto known = generationPatterns.find(sample.allocationGeneration);
                    if (known == generationPatterns.end()) {
                        lifecycleFailed.store(true, std::memory_order_relaxed);
                        return;
                    }
                    expected = known->second;
                }
                if (sample.memoryHandle != 51 ||
                    sample.identity.allocationGeneration != sample.allocationGeneration ||
                    !std::all_of(sample.bytes.begin(), sample.bytes.end(),
                        [expected](uint8_t byte) { return byte == expected; })) {
                    lifecycleFailed.store(true, std::memory_order_relaxed);
                    return;
                }
                ++lifecycleReads;
            }
        });
        std::thread lifecycleWriter([&] {
            lifecycleStart.store(true, std::memory_order_release);
            for (int i = 0; i < 150; ++i) {
                if (!lifecycleSpace.unmapBuffer(lifecycleVa) ||
                    !lifecycleSpace.unregisterMemory(51) ||
                    !lifecycleMemory.unmapAllocation(51).ok) {
                    lifecycleFailed.store(true, std::memory_order_relaxed);
                    return;
                }
                const bool useOldPattern = (i & 1) != 0;
                const auto& bytes = useOldPattern ? oldBytes : newBytes;
                const auto recreated = lifecycleMemory.mapAllocation(51, bytes.data(), bytes.size());
                if (!recreated.ok ||
                    !lifecycleSpace.registerMemory(51, bytes.size(), recreated.generation)) {
                    lifecycleFailed.store(true, std::memory_order_relaxed);
                    return;
                }
                const uint8_t pattern = useOldPattern ? 0x26 : 0xD6;
                {
                    std::lock_guard<std::mutex> lock(generationPatternsMutex);
                    if (!generationPatterns.emplace(recreated.generation, pattern).second) {
                        lifecycleFailed.store(true, std::memory_order_relaxed);
                        return;
                    }
                }
                if (!lifecycleSpace.mapBufferAt(51, 0, 0x1000, lifecycleVa)) {
                    lifecycleFailed.store(true, std::memory_order_relaxed);
                    return;
                }
            }
        });
        lifecycleWriter.join();
        lifecycleReader.join();
        assert(!lifecycleFailed.load());
        assert(lifecycleReads.load() > 0);
        assert(lifecycleSpace.mappingCount() == 1);
    }

    std::cout << "Guest GPU buffer snapshot lifetime tests: PASS\n";
}
