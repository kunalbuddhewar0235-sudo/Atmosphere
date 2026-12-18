#include "vulkan_guest_buffer_cache.h"
#include <cassert>
#include <cstdint>
#include <cstring>
#include <atomic>
#include <mutex>
#include <thread>
#include <map>
#include <type_traits>
#include <vector>

namespace {
template <typename T> T handle(uintptr_t value) {
    if constexpr (std::is_pointer_v<T>) return reinterpret_cast<T>(value);
    else return static_cast<T>(value);
}
std::map<VkBuffer, std::vector<uint8_t>> buffers;
std::map<VkDeviceMemory, std::vector<uint8_t>> memories;
std::map<VkBuffer, VkDeviceMemory> bindings;
uint64_t nextHandle = 10;
size_t destroyedBuffers = 0;
size_t freedMemories = 0;
size_t memoryAllocations = 0;
size_t freedMemoriesAtLastAllocation = 0;
bool padMemoryRequirements = false;
VkDeviceSize nextMemoryRequirementsOverride = 0;
VkMemoryPropertyFlags configuredMemoryTypes[2] = {
    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, 0};
uint32_t configuredMemoryTypeCount = 1;
uint32_t configuredMemoryTypeBits = 1;
uint32_t lastAllocatedMemoryTypeIndex = UINT32_MAX;
VkDeviceSize lastMappedRangeSize = 0;
size_t flushedMemoryRanges = 0;
VkMappedMemoryRange lastFlushedRange{};
VkResult flushMemoryResult = VK_SUCCESS;
}

extern "C" VKAPI_ATTR VkResult VKAPI_CALL vkCreateBuffer(
    VkDevice, const VkBufferCreateInfo* info, const VkAllocationCallbacks*, VkBuffer* out) {
    *out = handle<VkBuffer>(static_cast<uintptr_t>(nextHandle++));
    buffers[*out] = std::vector<uint8_t>(static_cast<size_t>(info->size));
    return VK_SUCCESS;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkGetBufferMemoryRequirements(
    VkDevice, VkBuffer buffer, VkMemoryRequirements* out) {
    const VkDeviceSize requested = buffers.at(buffer).size();
    // Permit one exact allocation-size override to reproduce mixed-size
    // allocations where only a later Vulkan buffer receives alignment padding.
    if (nextMemoryRequirementsOverride != 0) {
        out->size = nextMemoryRequirementsOverride;
        nextMemoryRequirementsOverride = 0;
    } else {
        // Simulate an implementation that rounds the backing allocation up.
        out->size = padMemoryRequirements
            ? ((requested + 7u) / 8u) * 8u : requested;
    }
    out->alignment = 1;
    out->memoryTypeBits = configuredMemoryTypeBits;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkGetPhysicalDeviceMemoryProperties(
    VkPhysicalDevice, VkPhysicalDeviceMemoryProperties* out) {
    *out = {};
    out->memoryTypeCount = configuredMemoryTypeCount;
    for (uint32_t i = 0; i < configuredMemoryTypeCount; ++i)
        out->memoryTypes[i].propertyFlags = configuredMemoryTypes[i];
}
extern "C" VKAPI_ATTR VkResult VKAPI_CALL vkAllocateMemory(
    VkDevice, const VkMemoryAllocateInfo* info, const VkAllocationCallbacks*, VkDeviceMemory* out) {
    *out = handle<VkDeviceMemory>(static_cast<uintptr_t>(nextHandle++));
    ++memoryAllocations;
    freedMemoriesAtLastAllocation = freedMemories;
    lastAllocatedMemoryTypeIndex = info->memoryTypeIndex;
    memories[*out] = std::vector<uint8_t>(static_cast<size_t>(info->allocationSize));
    return VK_SUCCESS;
}
extern "C" VKAPI_ATTR VkResult VKAPI_CALL vkBindBufferMemory(
    VkDevice, VkBuffer buffer, VkDeviceMemory memory, VkDeviceSize) {
    bindings[buffer] = memory;
    return VK_SUCCESS;
}
extern "C" VKAPI_ATTR VkResult VKAPI_CALL vkMapMemory(
    VkDevice, VkDeviceMemory memory, VkDeviceSize, VkDeviceSize size,
    VkMemoryMapFlags, void** out) {
    lastMappedRangeSize = size;
    *out = memories.at(memory).data();
    return VK_SUCCESS;
}
extern "C" VKAPI_ATTR VkResult VKAPI_CALL vkFlushMappedMemoryRanges(
    VkDevice, uint32_t rangeCount, const VkMappedMemoryRange* ranges) {
    ++flushedMemoryRanges;
    if (rangeCount == 1 && ranges != nullptr) lastFlushedRange = ranges[0];
    return flushMemoryResult;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkUnmapMemory(VkDevice, VkDeviceMemory) {}
extern "C" VKAPI_ATTR void VKAPI_CALL vkDestroyBuffer(
    VkDevice, VkBuffer buffer, const VkAllocationCallbacks*) {
    ++destroyedBuffers;
    buffers.erase(buffer);
    bindings.erase(buffer);
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkFreeMemory(
    VkDevice, VkDeviceMemory memory, const VkAllocationCallbacks*) {
    ++freedMemories;
    memories.erase(memory);
}

int main() {
    using peanuts::vulkan::GuestBuffer;
    using peanuts::vulkan::GuestBufferCache;
    const auto physical = handle<VkPhysicalDevice>(1);
    const auto device = handle<VkDevice>(2);
    GuestBufferCache cache(physical, device);
    const uint8_t original[] = {0x10, 0x20, 0x30, 0x40};
    const uint8_t updated[] = {0xA0, 0xB0, 0xC0, 0xD0};
    const VkBufferUsageFlags usage = VK_BUFFER_USAGE_VERTEX_BUFFER_BIT;
    std::string error;

    // The production external-allocation admission path must serialize the
    // capacity preflight and Rust accounting update as one operation.
    // Eight racing threads try to reserve 1 KiB apiece against a 4 KiB cap.
    {
        constexpr uint64_t budgetBytes = 4096;
        constexpr uint64_t requestBytes = 1024;
        constexpr uint32_t threadCount = 8;
        constexpr uint32_t attemptsPerThread = 8;
        GuestBufferCache admission(physical, device, budgetBytes);
        std::atomic<bool> start{false};
        std::atomic<bool> failed{false};
        std::atomic<uint32_t> accepted{0};
        std::atomic<uint32_t> rejected{0};
        std::mutex idsMutex;
        std::vector<uint64_t> ids;
        ids.reserve(budgetBytes / requestBytes);
        std::vector<std::thread> workers;
        workers.reserve(threadCount);

        for (uint32_t thread = 0; thread < threadCount; ++thread) {
            workers.emplace_back([&] {
                while (!start.load(std::memory_order_acquire))
                    std::this_thread::yield();
                for (uint32_t attempt = 0; attempt < attemptsPerThread; ++attempt) {
                    uint64_t id = 0;
                    std::string localError;
                    if (admission.reserveExternalAllocation(requestBytes, id, localError)) {
                        if (id == 0) {
                            failed.store(true, std::memory_order_relaxed);
                            return;
                        }
                        {
                            std::lock_guard<std::mutex> lock(idsMutex);
                            ids.push_back(id);
                        }
                        accepted.fetch_add(1, std::memory_order_relaxed);
                    } else if (localError == "guestBufferCacheHardVramBudgetExceeded") {
                        rejected.fetch_add(1, std::memory_order_relaxed);
                    } else {
                        failed.store(true, std::memory_order_relaxed);
                        return;
                    }
                }
            });
        }
        start.store(true, std::memory_order_release);
        for (auto& worker : workers) worker.join();

        VramManagerStatsFfi stats{};
        const auto manager = admission.memoryManager();
        assert(!failed.load());
        assert(accepted.load() == budgetBytes / requestBytes);
        assert(rejected.load() ==
               threadCount * attemptsPerThread - budgetBytes / requestBytes);
        assert(ids.size() == budgetBytes / requestBytes);
        assert(manager && manager->stats(stats));
        assert(stats.used_bytes == budgetBytes);
        assert(stats.allocation_count == budgetBytes / requestBytes);

        for (const uint64_t id : ids)
            assert(manager->forget(id) == PEANUTS_VRAM_STATUS_OK);
        assert(manager->stats(stats));
        assert(stats.used_bytes == 0 && stats.allocation_count == 0);
    }

    // Upload must not overwrite a caller-owned output and orphan its existing
    // Vulkan handles.
    GuestBuffer occupied{};
    occupied.buffer = handle<VkBuffer>(0x991);
    occupied.memory = handle<VkDeviceMemory>(0x992);
    occupied.size = 16;
    assert(!uploadGuestBuffer(physical, device, original, sizeof(original),
                              usage, occupied, error));
    assert(error == "guestBufferOutputNotEmpty");
    assert(occupied.buffer == handle<VkBuffer>(0x991));
    assert(occupied.memory == handle<VkDeviceMemory>(0x992));
    assert(occupied.size == 16);
    GuestBuffer* first = nullptr;
    bool hit = false;

    assert(cache.acquire(0x111, 1, original, sizeof(original), usage, first, hit, error));
    assert(first != nullptr && !hit && cache.misses() == 1 && cache.hits() == 0);
    const VkBuffer firstHandle = first->buffer;
    const VkDeviceMemory firstMemory = first->memory;
    assert(memories.at(firstMemory)[0] == 0x10 && memories.at(firstMemory)[3] == 0x40);

    GuestBuffer* unchanged = nullptr;
    assert(cache.acquire(0x111, 1, original, sizeof(original), usage, unchanged, hit, error));
    assert(hit && unchanged->buffer == firstHandle && cache.hits() == 1);

    // Submitted work references the old buffer. Replacing its revision retires,
    // rather than destroys, that resource until the submission serial completes.
    cache.markUsed(0x111, usage, 7);
    GuestBuffer* changed = nullptr;
    assert(cache.acquire(0x111, 2, updated, sizeof(updated), usage, changed, hit, error));
    assert(!hit && changed->buffer != firstHandle);
    assert(cache.liveCount() == 1 && cache.retiredCount() == 1);
    assert(buffers.count(firstHandle) == 1 && memories.count(firstMemory) == 1);
    assert(memories.at(changed->memory)[0] == 0xA0 && memories.at(changed->memory)[3] == 0xD0);

    cache.collect(6);
    assert(cache.retiredCount() == 1);
    assert(buffers.count(firstHandle) == 1 && memories.count(firstMemory) == 1);
    cache.collect(7);
    assert(cache.retiredCount() == 0);
    assert(buffers.count(firstHandle) == 0 && memories.count(firstMemory) == 0);
    assert(destroyedBuffers == 1 && freedMemories == 1);

    // A recycled guest allocation must use a distinct allocation-generation key.
    GuestBuffer* recycled = nullptr;
    assert(cache.acquire(0x222, 1, original, sizeof(original), usage, recycled, hit, error));
    assert(!hit && recycled->buffer != changed->buffer);
    assert(cache.misses() == 3);

    // Invalid uploads leave cache contents and counters unchanged.
    GuestBuffer* invalid = nullptr;
    assert(!cache.acquire(0x222, 0, original, sizeof(original), usage, invalid, hit, error));
    assert(invalid == nullptr && error == "invalidGuestBufferCacheKeyOrUpload");
    assert(cache.liveCount() == 2 && cache.misses() == 3);

    // reset is only valid after the owner has waited for device idle.
    cache.reset();
    assert(cache.liveCount() == 0 && cache.retiredCount() == 0);
    assert(buffers.empty() && memories.empty());
    assert(destroyedBuffers == 3 && freedMemories == 3);
    // A bounded cache rejects growth before allocating beyond its byte budget.
    {
        GuestBufferCache bounded(physical, device, 8);
        const uint8_t fourBytes[] = {1, 2, 3, 4};
        GuestBuffer* a = nullptr;
        GuestBuffer* b = nullptr;
        GuestBuffer* overflow = nullptr;
        assert(bounded.acquire(0x301, 1, fourBytes, sizeof(fourBytes), usage, a, hit, error));
        assert(bounded.acquire(0x302, 1, fourBytes, sizeof(fourBytes), usage, b, hit, error));
        assert(bounded.allocatedBytes() == 8 && bounded.maxBytes() == 8);
        assert(!bounded.acquire(0x303, 1, fourBytes, sizeof(fourBytes), usage, overflow, hit, error));
        assert(overflow == nullptr && error == "guestBufferCacheCapacityExceeded");
        assert(bounded.liveCount() == 2 && bounded.allocatedBytes() == 8);
        for (int cycle = 0; cycle < 8; ++cycle) {
            bounded.reset();
            assert(bounded.liveCount() == 0 && bounded.retiredCount() == 0);
            assert(bounded.allocatedBytes() == 0);
            assert(bounded.acquire(0x400 + static_cast<uint64_t>(cycle), 1,
                                  fourBytes, sizeof(fourBytes), usage, a, hit, error));
            assert(bounded.allocatedBytes() == 4);
        }
        bounded.reset();
        assert(bounded.allocatedBytes() == 0 && bounded.liveCount() == 0);
    }
    // Cache capacity is charged to VkMemoryRequirements::size, not only
    // the smaller guest-visible VkBuffer size.
    {
        padMemoryRequirements = true;
        GuestBufferCache padded(physical, device, 8);
        const uint8_t fourBytes[] = {0x41, 0x42, 0x43, 0x44};
        GuestBuffer* firstPadded = nullptr;
        GuestBuffer* secondPadded = nullptr;
        assert(padded.acquire(0x480, 1, fourBytes, sizeof(fourBytes),
                              usage, firstPadded, hit, error));
        assert(firstPadded != nullptr);
        assert(firstPadded->size == sizeof(fourBytes));
        assert(firstPadded->allocationSize == 8);
        assert(padded.allocatedBytes() == 8);
        const size_t buffersBeforeRejectedUpload = buffers.size();
        assert(!padded.acquire(0x481, 1, fourBytes, sizeof(fourBytes),
                               usage, secondPadded, hit, error));
        assert(secondPadded == nullptr);
        assert(error == "guestBufferCacheCapacityExceeded");
        assert(buffers.size() == buffersBeforeRejectedUpload);
        assert(padded.liveCount() == 1 && padded.allocatedBytes() == 8);
        assert(padded.reset());
        assert(padded.allocatedBytes() == 0);

        // The production lease API must enforce the same padded-allocation
        // budget. This mirrors the guest draw path, not just legacy probes.
        peanuts::gpu::GuestGpuAllocationIdentity leaseIdentity{
            0x482, 1, 0, sizeof(fourBytes)};
        peanuts::gpu::GuestGpuAllocationIdentity secondLeaseIdentity{
            0x483, 1, 0, sizeof(fourBytes)};
        peanuts::vulkan::GuestBufferLease firstPaddedLease;
        peanuts::vulkan::GuestBufferLease secondPaddedLease;
        assert(padded.acquireLease(leaseIdentity, 1, fourBytes,
            sizeof(fourBytes), usage, firstPaddedLease, hit, error));
        assert(firstPaddedLease && firstPaddedLease->allocationSize == 8);
        assert(padded.allocatedBytes() == 8);
        assert(!padded.acquireLease(secondLeaseIdentity, 1, fourBytes,
            sizeof(fourBytes), usage, secondPaddedLease, hit, error));
        assert(!secondPaddedLease && error == "guestBufferCacheCapacityExceeded");
        assert(padded.liveCount() == 1 && padded.allocatedBytes() == 8);
        firstPaddedLease.reset();
        assert(padded.reset());
        assert(padded.allocatedBytes() == 0);
        padMemoryRequirements = false;
    }
    // The lease-backed production path must also reject a later allocation
    // whose Vulkan alignment padding would put the aggregate above budget.
    // The first 4-byte buffer consumes 4 bytes; the second is still a
    // 4-byte guest buffer but Vulkan requires an 8-byte device allocation.
    {
        GuestBufferCache mixedPadding(physical, device, 10);
        const uint8_t fourBytes[] = {0x51, 0x52, 0x53, 0x54};
        peanuts::gpu::GuestGpuAllocationIdentity firstIdentity{
            0x484, 1, 0, sizeof(fourBytes)};
        peanuts::gpu::GuestGpuAllocationIdentity paddedIdentity{
            0x485, 1, 0, sizeof(fourBytes)};
        peanuts::vulkan::GuestBufferLease firstLease;
        peanuts::vulkan::GuestBufferLease rejectedLease;
        assert(mixedPadding.acquireLease(firstIdentity, 1, fourBytes,
            sizeof(fourBytes), usage, firstLease, hit, error));
        assert(firstLease && firstLease->allocationSize == sizeof(fourBytes));
        assert(mixedPadding.allocatedBytes() == sizeof(fourBytes));
        const size_t buffersBeforePaddedUpload = buffers.size();
        const size_t memoriesBeforePaddedUpload = memories.size();
        nextMemoryRequirementsOverride = 8;
        assert(!mixedPadding.acquireLease(paddedIdentity, 1, fourBytes,
            sizeof(fourBytes), usage, rejectedLease, hit, error));
        assert(!rejectedLease && error == "guestBufferCacheCapacityExceeded");
        assert(mixedPadding.liveCount() == 1);
        assert(mixedPadding.allocatedBytes() == sizeof(fourBytes));
        // The rejected VkBuffer is destroyed without allocating backing memory.
        assert(buffers.size() == buffersBeforePaddedUpload);
        assert(memories.size() == memoriesBeforePaddedUpload);
        firstLease.reset();
        assert(mixedPadding.reset());
        assert(mixedPadding.allocatedBytes() == 0);
    }
    // Reclaim a completed, unleased cache entry before allocating the next
    // VkDeviceMemory block. The old implementation allocated first, then
    // evicted, creating an avoidable peak and allowing OOM before eviction.
    {
        GuestBufferCache pressured(physical, device, 4);
        const uint8_t fourBytes[] = {0x61, 0x62, 0x63, 0x64};
        peanuts::gpu::GuestGpuAllocationIdentity firstIdentity{
            0x486, 1, 0, sizeof(fourBytes)};
        peanuts::gpu::GuestGpuAllocationIdentity secondIdentity{
            0x487, 1, 0, sizeof(fourBytes)};
        peanuts::vulkan::GuestBufferLease firstLease;
        peanuts::vulkan::GuestBufferLease secondLease;
        assert(pressured.acquireLease(firstIdentity, 1, fourBytes,
            sizeof(fourBytes), usage, firstLease, hit, error));
        assert(firstLease && pressured.allocatedBytes() == sizeof(fourBytes));
        firstLease.reset();

        const size_t allocationsBefore = memoryAllocations;
        const size_t freesBefore = freedMemories;
        assert(pressured.acquireLease(secondIdentity, 1, fourBytes,
            sizeof(fourBytes), usage, secondLease, hit, error));
        assert(secondLease && pressured.liveCount() == 1);
        assert(memoryAllocations == allocationsBefore + 1);
        assert(freedMemoriesAtLastAllocation == freesBefore + 1);
        assert(pressured.allocatedBytes() == sizeof(fourBytes));
        secondLease.reset();
        assert(pressured.reset());
        assert(pressured.allocatedBytes() == 0);
    }
    // A retained lease pins the exact old revision after replacement. Even
    // after its GPU serial completes, collection must wait for CPU lease release.
    {
        GuestBufferCache leased(physical, device);
        peanuts::vulkan::GuestBufferLease oldLease;
        peanuts::vulkan::GuestBufferLease newLease;
        const uint8_t revisionOne[] = {0x11, 0x12, 0x13, 0x14};
        const uint8_t revisionTwo[] = {0x21, 0x22, 0x23, 0x24};
        assert(leased.acquireLease(0x501, 1, revisionOne, sizeof(revisionOne),
                                   usage, oldLease, hit, error));
        assert(oldLease && oldLease->buffer != VK_NULL_HANDLE && !hit);
        const VkBuffer oldLeaseBuffer = oldLease->buffer;
        leased.markUsed(oldLease, 11);
        assert(leased.acquireLease(0x501, 2, revisionTwo, sizeof(revisionTwo),
                                   usage, newLease, hit, error));
        assert(newLease && newLease->buffer != oldLeaseBuffer && !hit);
        assert(leased.retiredCount() == 1);
        leased.collect(11);
        assert(leased.retiredCount() == 1);
        assert(buffers.count(oldLeaseBuffer) == 1);
        oldLease.reset();
        leased.collect(11);
        assert(leased.retiredCount() == 0);
        assert(buffers.count(oldLeaseBuffer) == 0);
        // reset must not discard accounting while a live lease still owns
        // a buffer; callers can release the lease and retry safely.
        const uint64_t bytesWithLease = leased.allocatedBytes();
        assert(bytesWithLease == sizeof(revisionTwo));
        assert(!leased.reset());
        assert(leased.allocatedBytes() == bytesWithLease);
        newLease.reset();
        assert(leased.reset());
        assert(leased.allocatedBytes() == 0);
    }
    // A lease may accidentally outlive its cache. Once the cache marks the
    // device lifetime dead, releasing that lease must not call Vulkan with the
    // stale VkDevice handle (the subsequent vkDestroyDevice owns final cleanup).
    {
        peanuts::vulkan::GuestBufferLease orphanedLease;
        {
            GuestBufferCache shortLived(physical, device);
            assert(shortLived.acquireLease(0x601, 1, original, sizeof(original),
                                           usage, orphanedLease, hit, error));
            assert(orphanedLease);
        }
        const size_t buffersAfterCache = destroyedBuffers;
        const size_t memoriesAfterCache = freedMemories;
        orphanedLease.reset();
        assert(destroyedBuffers == buffersAfterCache);
        assert(freedMemories == memoriesAfterCache);
    }

    // Exact guest allocation identity: every tuple component participates in
    // equality. These entries must remain distinct even where a hash-based
    // implementation could theoretically collide.
    {
        GuestBufferCache exact(physical, device);
        peanuts::gpu::GuestGpuAllocationIdentity base{0x701, 9, 0x100, 4};
        peanuts::gpu::GuestGpuAllocationIdentity otherGeneration{0x701, 10, 0x100, 4};
        peanuts::gpu::GuestGpuAllocationIdentity otherOffset{0x701, 9, 0x104, 4};
        peanuts::gpu::GuestGpuAllocationIdentity otherHandle{0x702, 9, 0x100, 4};
        peanuts::gpu::GuestGpuAllocationIdentity otherSize{0x701, 9, 0x100, 3};
        const uint8_t four[] = {1, 2, 3, 4};
        const uint8_t three[] = {1, 2, 3};
        peanuts::vulkan::GuestBufferLease leases[5];
        const peanuts::gpu::GuestGpuAllocationIdentity identities[] = {
            base, otherGeneration, otherOffset, otherHandle, otherSize
        };
        for (size_t i = 0; i < 5; ++i) {
            bool exactHit = false;
            const uint8_t* data = i == 4 ? three : four;
            const VkDeviceSize bytes = i == 4 ? sizeof(three) : sizeof(four);
            assert(exact.acquireLease(identities[i], 1, data, bytes, usage,
                                      leases[i], exactHit, error));
            assert(leases[i] && !exactHit);
            for (size_t j = 0; j < i; ++j)
                assert(leases[i]->buffer != leases[j]->buffer);
        }
        peanuts::vulkan::GuestBufferLease repeated;
        bool exactHit = false;
        assert(exact.acquireLease(base, 1, four, sizeof(four), usage,
                                  repeated, exactHit, error));
        assert(exactHit && repeated->buffer == leases[0]->buffer);
        peanuts::gpu::GuestGpuAllocationIdentity invalid{};
        assert(!exact.acquireLease(invalid, 1, four, sizeof(four), usage,
                                   repeated, exactHit, error));
        assert(error == "invalidGuestBufferCacheIdentityOrUpload");
        repeated.reset();
        for (auto& lease : leases) lease.reset();
        assert(exact.reset());
        assert(exact.liveCount() == 0 && exact.allocatedBytes() == 0);
    }
    // LRU pressure: a completed, unleased cache entry is destroyed before
    // admitting a new buffer once the 80% soft threshold is crossed.
    {
        GuestBufferCache lru(physical, device, 8);
        const uint8_t four[] = {0x61, 0x62, 0x63, 0x64};
        peanuts::gpu::GuestGpuAllocationIdentity firstIdentity{0x801, 1, 0, 4};
        peanuts::gpu::GuestGpuAllocationIdentity secondIdentity{0x802, 1, 0, 4};
        peanuts::vulkan::GuestBufferLease firstLease;
        peanuts::vulkan::GuestBufferLease secondLease;
        assert(lru.acquireLease(firstIdentity, 1, four, sizeof(four), usage,
                                firstLease, hit, error));
        const VkBuffer firstBuffer = firstLease->buffer;
        firstLease.reset();
        assert(lru.acquireLease(secondIdentity, 1, four, sizeof(four), usage,
                                secondLease, hit, error));
        assert(!hit);
        assert(buffers.count(firstBuffer) == 0);
        assert(lru.liveCount() == 1 && lru.allocatedBytes() == 4);
        assert(secondLease && buffers.count(secondLease->buffer) == 1);
        secondLease.reset();
        assert(lru.reset());
        assert(lru.allocatedBytes() == 0);
    }

    // In-flight entries are not eviction candidates. At the next pressure
    // point, the older completed entry can be reclaimed instead; after its
    // fence serial is collected, the formerly in-flight entry becomes eligible.
    {
        GuestBufferCache safe(physical, device, 12);
        const uint8_t four[] = {0x71, 0x72, 0x73, 0x74};
        peanuts::gpu::GuestGpuAllocationIdentity inFlightIdentity{0x811, 1, 0, 4};
        peanuts::gpu::GuestGpuAllocationIdentity completedIdentity{0x812, 1, 0, 4};
        peanuts::gpu::GuestGpuAllocationIdentity incomingIdentity{0x813, 1, 0, 4};
        peanuts::gpu::GuestGpuAllocationIdentity afterFenceIdentity{0x814, 1, 0, 4};
        peanuts::vulkan::GuestBufferLease inFlightLease;
        peanuts::vulkan::GuestBufferLease completedLease;
        peanuts::vulkan::GuestBufferLease incomingLease;
        peanuts::vulkan::GuestBufferLease afterFenceLease;
        assert(safe.acquireLease(inFlightIdentity, 1, four, sizeof(four), usage,
                                 inFlightLease, hit, error));
        const VkBuffer inFlightBuffer = inFlightLease->buffer;
        safe.markUsed(inFlightLease, 7);
        inFlightLease.reset();

        assert(safe.acquireLease(completedIdentity, 1, four, sizeof(four), usage,
                                 completedLease, hit, error));
        const VkBuffer completedBuffer = completedLease->buffer;
        completedLease.reset();

        assert(safe.acquireLease(incomingIdentity, 1, four, sizeof(four), usage,
                                 incomingLease, hit, error));
        const VkBuffer incomingBuffer = incomingLease->buffer;
        assert(buffers.count(inFlightBuffer) == 1);
        assert(buffers.count(completedBuffer) == 0);
        assert(buffers.count(incomingBuffer) == 1);
        assert(safe.liveCount() == 2 && safe.allocatedBytes() == 8);

        incomingLease.reset();
        safe.collect(7);
        assert(safe.acquireLease(afterFenceIdentity, 1, four, sizeof(four), usage,
                                 afterFenceLease, hit, error));
        assert(buffers.count(inFlightBuffer) == 0);
        assert(buffers.count(incomingBuffer) == 1);
        assert(afterFenceLease && buffers.count(afterFenceLease->buffer) == 1);
        afterFenceLease.reset();
        assert(safe.reset());
        assert(safe.allocatedBytes() == 0);
    }
    // Android memory-pressure trimming reclaims completed, unleased entries
    // and reports when raw-pointer or in-flight resources prevent the target.
    {
        GuestBufferCache trim(physical, device, 16);
        const uint8_t four[] = {0x91, 0x92, 0x93, 0x94};
        peanuts::gpu::GuestGpuAllocationIdentity one{0x901, 1, 0, 4};
        peanuts::gpu::GuestGpuAllocationIdentity two{0x902, 1, 0, 4};
        peanuts::vulkan::GuestBufferLease oneLease;
        peanuts::vulkan::GuestBufferLease twoLease;
        assert(trim.acquireLease(one, 1, four, sizeof(four), usage,
                                 oneLease, hit, error));
        assert(trim.acquireLease(two, 1, four, sizeof(four), usage,
                                 twoLease, hit, error));
        oneLease.reset();
        twoLease.reset();
        size_t evicted = 0;
        uint64_t freed = 0;
        assert(trim.trimToTarget(0, evicted, freed, error));
        assert(error.empty());
        assert(evicted == 2 && freed == 8);
        assert(trim.allocatedBytes() == 0 && trim.liveCount() == 0);
    }
    {
        GuestBufferCache pinned(physical, device, 8);
        const uint8_t four[] = {0xA1, 0xA2, 0xA3, 0xA4};
        GuestBuffer* raw = nullptr;
        assert(pinned.acquire(0x911, 1, four, sizeof(four), usage, raw, hit, error));
        size_t evicted = 0;
        uint64_t freed = 0;
        assert(!pinned.trimToTarget(0, evicted, freed, error));
        assert(error == "guestBufferCacheTrimTargetNotReached");
        assert(evicted == 0 && freed == 0);
        assert(pinned.allocatedBytes() == 4 && pinned.liveCount() == 1);
        assert(pinned.reset());
    }
    // Prefer the UMA/device-local memory type when it is compatible,
    // while retaining coherent host-visible memory as a safe fallback.
    {
        configuredMemoryTypeCount = 2;
        configuredMemoryTypeBits = 3;
        configuredMemoryTypes[0] =
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        configuredMemoryTypes[1] = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
            VK_MEMORY_PROPERTY_HOST_COHERENT_BIT | VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
        const uint8_t data[] = {0xB1, 0xB2, 0xB3, 0xB4};
        GuestBuffer direct{};
        const size_t flushesBefore = flushedMemoryRanges;
        assert(uploadGuestBuffer(physical, device, data, sizeof(data), usage, direct, error));
        assert(lastAllocatedMemoryTypeIndex == 1);
        assert(lastMappedRangeSize == direct.allocationSize);
        assert(flushedMemoryRanges == flushesBefore);
        assert(memories.at(direct.memory)[0] == 0xB1);
        destroyGuestBuffer(device, direct);
    }

    // If only non-coherent host-visible memory is available, map the complete
    // allocation and flush the whole allocation before exposing the buffer.
    {
        configuredMemoryTypeCount = 1;
        configuredMemoryTypeBits = 1;
        configuredMemoryTypes[0] = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT;
        const uint8_t data[] = {0xC1, 0xC2, 0xC3, 0xC4};
        GuestBuffer direct{};
        const size_t flushesBefore = flushedMemoryRanges;
        assert(uploadGuestBuffer(physical, device, data, sizeof(data), usage, direct, error));
        assert(lastAllocatedMemoryTypeIndex == 0);
        assert(lastMappedRangeSize == direct.allocationSize);
        assert(flushedMemoryRanges == flushesBefore + 1);
        assert(lastFlushedRange.memory == direct.memory);
        assert(lastFlushedRange.offset == 0);
        assert(lastFlushedRange.size == VK_WHOLE_SIZE);
        assert(memories.at(direct.memory)[0] == 0xC1);
        destroyGuestBuffer(device, direct);
    }

    configuredMemoryTypeCount = 1;
    configuredMemoryTypeBits = 1;
    configuredMemoryTypes[0] =
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    return 0;
}
