#include <jni.h>
#include <vulkan/vulkan.h>
#include "vulkan_guest_buffer_cache.h"
#include <array>
#include <atomic>
#include <cstdint>
#include <string>
#include <mutex>
#include <thread>
#include <vector>

namespace {
std::string concurrencyReport(bool ok, const char* stage, const char* detail = "") {
    std::string out = std::string("{\"ok\":") + (ok ? "true" : "false") +
        ",\"stage\":\"" + stage + "\"";
    if (detail && *detail) out += std::string(",\"detail\":\"") + detail + "\"";
    return out + "}";
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestBufferCacheConcurrencyTest(
    JNIEnv* env, jobject) {
    VkInstance instance = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    peanuts::vulkan::GuestBufferCache* cache = nullptr;
    auto finish = [&](const std::string& json) -> jstring {
        if (device != VK_NULL_HANDLE) vkDeviceWaitIdle(device);
        if (cache) { cache->reset(); delete cache; cache = nullptr; }
        if (device != VK_NULL_HANDLE) vkDestroyDevice(device, nullptr);
        if (instance != VK_NULL_HANDLE) vkDestroyInstance(instance, nullptr);
        return env->NewStringUTF(json.c_str());
    };

    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "Peanuts Phase 0.86 cache concurrency";
    app.apiVersion = VK_API_VERSION_1_0;
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    VkResult vr = vkCreateInstance(&ici, nullptr, &instance);
    if (vr != VK_SUCCESS) return finish(concurrencyReport(false, "vkCreateInstance"));
    uint32_t count = 0;
    vr = vkEnumeratePhysicalDevices(instance, &count, nullptr);
    if (vr != VK_SUCCESS || count == 0)
        return finish(concurrencyReport(false, "physicalDeviceUnavailable"));
    std::vector<VkPhysicalDevice> devices(count);
    vr = vkEnumeratePhysicalDevices(instance, &count, devices.data());
    if (vr != VK_SUCCESS) return finish(concurrencyReport(false, "enumeratePhysicalDevices"));
    physical = devices.front();
    VkPhysicalDeviceProperties properties{};
    vkGetPhysicalDeviceProperties(physical, &properties);
    uint32_t familyCount = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, nullptr);
    std::vector<VkQueueFamilyProperties> families(familyCount);
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, families.data());
    uint32_t family = UINT32_MAX;
    for (uint32_t i = 0; i < familyCount; ++i)
        if (families[i].queueCount && (families[i].queueFlags & VK_QUEUE_TRANSFER_BIT)) {
            family = i; break;
        }
    if (family == UINT32_MAX)
        return finish(concurrencyReport(false, "transferQueueUnavailable"));
    float priority = 1.0f;
    VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qci.queueFamilyIndex = family; qci.queueCount = 1; qci.pQueuePriorities = &priority;
    VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci.queueCreateInfoCount = 1; dci.pQueueCreateInfos = &qci;
    vr = vkCreateDevice(physical, &dci, nullptr, &device);
    if (vr != VK_SUCCESS) return finish(concurrencyReport(false, "vkCreateDevice"));

    constexpr uint32_t threadCount = 8;
    constexpr uint32_t hitIterations = 128;
    constexpr uint32_t revisionIterations = 32;
    constexpr VkDeviceSize payloadSize = 256;
    constexpr VkBufferUsageFlags usage =
        VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    cache = new peanuts::vulkan::GuestBufferCache(physical, device, 2ULL * 1024ULL * 1024ULL);

    // External Vulkan allocations and guest-cache uploads share one Rust VRAM
    // ledger. Race external reservations against one another and prove that
    // preflight plus accounting is atomic at the hard budget boundary.
    {
        constexpr uint64_t admissionBudget = 4096;
        constexpr uint64_t admissionBytes = 1024;
        constexpr uint32_t admissionThreads = 8;
        constexpr uint32_t attemptsPerThread = 8;
        peanuts::vulkan::GuestBufferCache admissionCache(
            VK_NULL_HANDLE, VK_NULL_HANDLE, admissionBudget);
        std::atomic<bool> admissionStart{false};
        std::atomic<bool> admissionFailed{false};
        std::atomic<uint32_t> acceptedReservations{0};
        std::atomic<uint32_t> rejectedReservations{0};
        std::mutex reservationIdsMutex;
        std::vector<uint64_t> reservationIds;
        reservationIds.reserve(admissionBudget / admissionBytes);
        std::vector<std::thread> admissionWorkers;
        admissionWorkers.reserve(admissionThreads);

        for (uint32_t thread = 0; thread < admissionThreads; ++thread) {
            admissionWorkers.emplace_back([&] {
                while (!admissionStart.load(std::memory_order_acquire))
                    std::this_thread::yield();
                for (uint32_t attempt = 0; attempt < attemptsPerThread; ++attempt) {
                    uint64_t allocationId = 0;
                    std::string localError;
                    if (admissionCache.reserveExternalAllocation(
                            admissionBytes, allocationId, localError)) {
                        if (allocationId == 0) {
                            admissionFailed.store(true, std::memory_order_relaxed);
                            return;
                        }
                        {
                            std::lock_guard<std::mutex> lock(reservationIdsMutex);
                            reservationIds.push_back(allocationId);
                        }
                        acceptedReservations.fetch_add(1, std::memory_order_relaxed);
                    } else if (localError == "guestBufferCacheHardVramBudgetExceeded") {
                        rejectedReservations.fetch_add(1, std::memory_order_relaxed);
                    } else {
                        admissionFailed.store(true, std::memory_order_relaxed);
                        return;
                    }
                }
            });
        }
        admissionStart.store(true, std::memory_order_release);
        for (auto& worker : admissionWorkers) worker.join();

        VramManagerStatsFfi admissionStats{};
        const auto admissionManager = admissionCache.memoryManager();
        if (admissionFailed.load() ||
            acceptedReservations.load() != admissionBudget / admissionBytes ||
            rejectedReservations.load() !=
                admissionThreads * attemptsPerThread -
                    admissionBudget / admissionBytes ||
            reservationIds.size() != admissionBudget / admissionBytes ||
            !admissionManager || !admissionManager->stats(admissionStats) ||
            admissionStats.used_bytes != admissionBudget ||
            admissionStats.allocation_count != admissionBudget / admissionBytes) {
            return finish(concurrencyReport(false, "atomicExternalAllocationAdmission"));
        }

        for (const uint64_t id : reservationIds) {
            if (admissionManager->forget(id) != PEANUTS_VRAM_STATUS_OK)
                return finish(concurrencyReport(false, "atomicAdmissionReservationCleanup"));
        }
        if (!admissionManager->stats(admissionStats) ||
            admissionStats.used_bytes != 0 || admissionStats.allocation_count != 0) {
            return finish(concurrencyReport(false, "atomicAdmissionAccountingCleanup"));
        }
    }

    std::array<uint8_t, payloadSize> sharedPayload{};
    sharedPayload.fill(0x86);
    peanuts::vulkan::GuestBuffer* initial = nullptr;
    bool hit = false;
    std::string error;
    if (!cache->acquire(0x860001, 1, sharedPayload.data(), sharedPayload.size(),
                        usage, initial, hit, error) || !initial || hit)
        return finish(concurrencyReport(false, "initialSharedAllocation", error.c_str()));

    // All threads race to reacquire the same immutable revision. The cache must
    // serialize lookup/counter updates and return cache hits without new uploads.
    std::atomic<bool> start{false};
    std::atomic<bool> failed{false};
    std::atomic<uint32_t> successfulHits{0};
    std::vector<std::thread> workers;
    workers.reserve(threadCount);
    for (uint32_t t = 0; t < threadCount; ++t) {
        workers.emplace_back([&, t] {
            (void)t;
            while (!start.load(std::memory_order_acquire)) std::this_thread::yield();
            for (uint32_t i = 0; i < hitIterations; ++i) {
                peanuts::vulkan::GuestBuffer* entry = nullptr;
                bool wasHit = false;
                std::string localError;
                if (!cache->acquire(0x860001, 1, sharedPayload.data(), sharedPayload.size(),
                                    usage, entry, wasHit, localError) || !entry || !wasHit) {
                    failed.store(true, std::memory_order_relaxed);
                    break;
                }
                successfulHits.fetch_add(1, std::memory_order_relaxed);
            }
        });
    }
    start.store(true, std::memory_order_release);
    for (auto& worker : workers) worker.join();
    workers.clear();
    if (failed.load() || successfulHits.load() != threadCount * hitIterations ||
        cache->hits() != threadCount * hitIterations)
        return finish(concurrencyReport(false, "concurrentCacheHits"));

    // Independent writer threads churn revisions for distinct allocation keys.
    // The cache lock protects its containers, counters, byte accounting and
    // Vulkan upload/retirement transitions during simultaneous callers.
    std::atomic<bool> revisionStart{false};
    std::atomic<uint32_t> completedWriters{0};
    for (uint32_t t = 0; t < threadCount; ++t) {
        workers.emplace_back([&, t] {
            std::array<uint8_t, payloadSize> payload{};
            while (!revisionStart.load(std::memory_order_acquire)) std::this_thread::yield();
            for (uint32_t revision = 1; revision <= revisionIterations; ++revision) {
                payload.fill(static_cast<uint8_t>((t * 17 + revision) & 0xFF));
                peanuts::vulkan::GuestBuffer* entry = nullptr;
                bool wasHit = false;
                std::string localError;
                const uint64_t key = 0x860100 + t;
                if (!cache->acquire(key, revision, payload.data(), payload.size(),
                                    usage, entry, wasHit, localError) || !entry ||
                    (revision == 1 && wasHit) || (revision > 1 && wasHit)) {
                    failed.store(true, std::memory_order_relaxed);
                    break;
                }
            }
            completedWriters.fetch_add(1, std::memory_order_relaxed);
        });
    }
    revisionStart.store(true, std::memory_order_release);
    for (auto& worker : workers) worker.join();
    if (failed.load() || completedWriters.load() != threadCount)
        return finish(concurrencyReport(false, "concurrentRevisionWriters"));

    const size_t expectedRetired = threadCount * (revisionIterations - 1);
    if (cache->liveCount() != threadCount + 1 ||
        cache->retiredCount() != expectedRetired ||
        cache->allocatedBytes() != (threadCount * revisionIterations + 1) * payloadSize)
        return finish(concurrencyReport(false, "postConcurrencyAccounting"));

    cache->collect(0);
    if (cache->retiredCount() != 0 ||
        cache->allocatedBytes() != (threadCount + 1) * payloadSize)
        return finish(concurrencyReport(false, "concurrentRetirementCollection"));

    const uint64_t expectedHits = threadCount * hitIterations;
    const uint64_t expectedMisses = 1 + threadCount * revisionIterations;
    if (cache->hits() != expectedHits || cache->misses() != expectedMisses)
        return finish(concurrencyReport(false, "concurrentCounters"));

    const std::string json =
        std::string("{\"ok\":true,\"stage\":\"complete\",\"deviceName\":\"") +
        properties.deviceName + "\",\"workerThreads\":8,\"simultaneousCacheHitRequests\":1024,"
        "\"concurrentRevisionWriters\":8,\"revisionsPerWriter\":32,"
        "\"expectedCacheHits\":1024,\"observedCacheHits\":1024,"
        "\"expectedMisses\":257,\"observedMisses\":257,"
        "\"liveEntriesBeforeFinalReset\":9,\"retiredEntriesAfterCollection\":0,"
        "\"trackedBytesAfterCollection\":2304,\"workerThreadsJoinedBeforeCleanup\":true,"
        "\"atomicExternalAdmissionWinners\":4,\"atomicExternalAdmissionRejected\":60,"
        "\"atomicExternalAdmissionBudgetBytes\":4096,"
        "\"atomicExternalAdmissionAccountingReturnedToZero\":true}";
    return finish(json);
}
