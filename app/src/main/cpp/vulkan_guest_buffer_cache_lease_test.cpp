#include <jni.h>
#include <vulkan/vulkan.h>
#include "vulkan_guest_buffer_cache.h"
#include <array>
#include <cstdint>
#include <string>
#include <vector>

namespace {
std::string leaseReport(bool ok, const char* stage, const char* detail = "") {
    std::string out = std::string("{\"ok\":") + (ok ? "true" : "false") +
        ",\"stage\":\"" + stage + "\"";
    if (detail && *detail) out += std::string(",\"detail\":\"") + detail + "\"";
    return out + "}";
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestBufferLeaseLifetimeTest(
    JNIEnv* env, jobject) {
    VkInstance instance = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    VkQueue queue = VK_NULL_HANDLE;
    VkCommandPool pool = VK_NULL_HANDLE;
    peanuts::vulkan::GuestBufferCache* cache = nullptr;
    peanuts::vulkan::GuestBufferLease oldLease;
    peanuts::vulkan::GuestBufferLease replacementLease;
    peanuts::vulkan::GuestBufferLease titleALease;
    peanuts::vulkan::GuestBufferLease titleBLease;
    peanuts::vulkan::GuestBufferLease titleBHitLease;
    std::array<peanuts::vulkan::GuestBufferLease, 2> submissionLeases{};
    std::array<VkFence, 2> fences{{VK_NULL_HANDLE, VK_NULL_HANDLE}};
    std::array<VkCommandBuffer, 2> commands{{VK_NULL_HANDLE, VK_NULL_HANDLE}};
    auto finish = [&](const std::string& json) -> jstring {
        if (device != VK_NULL_HANDLE) vkDeviceWaitIdle(device);
        for (auto& lease : submissionLeases) lease.reset();
        oldLease.reset();
        replacementLease.reset();
        titleALease.reset();
        titleBLease.reset();
        titleBHitLease.reset();
        if (cache) { cache->reset(); delete cache; cache = nullptr; }
        if (device != VK_NULL_HANDLE) {
            for (VkFence fence : fences)
                if (fence != VK_NULL_HANDLE) vkDestroyFence(device, fence, nullptr);
            if (pool != VK_NULL_HANDLE) vkDestroyCommandPool(device, pool, nullptr);
            vkDestroyDevice(device, nullptr);
        }
        if (instance != VK_NULL_HANDLE) vkDestroyInstance(instance, nullptr);
        return env->NewStringUTF(json.c_str());
    };

    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "Peanuts Phase 0.87 retained buffer leases";
    app.apiVersion = VK_API_VERSION_1_0;
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    VkResult vr = vkCreateInstance(&ici, nullptr, &instance);
    if (vr != VK_SUCCESS) return finish(leaseReport(false, "vkCreateInstance"));
    uint32_t count = 0;
    vr = vkEnumeratePhysicalDevices(instance, &count, nullptr);
    if (vr != VK_SUCCESS || count == 0)
        return finish(leaseReport(false, "physicalDeviceUnavailable"));
    std::vector<VkPhysicalDevice> physicals(count);
    vr = vkEnumeratePhysicalDevices(instance, &count, physicals.data());
    if (vr != VK_SUCCESS) return finish(leaseReport(false, "enumeratePhysicalDevices"));
    physical = physicals.front();
    VkPhysicalDeviceProperties properties{};
    vkGetPhysicalDeviceProperties(physical, &properties);
    uint32_t familyCount = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, nullptr);
    std::vector<VkQueueFamilyProperties> families(familyCount);
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, families.data());
    uint32_t family = UINT32_MAX;
    for (uint32_t i = 0; i < familyCount; ++i) {
        if (families[i].queueCount && (families[i].queueFlags & VK_QUEUE_TRANSFER_BIT)) {
            family = i; break;
        }
    }
    if (family == UINT32_MAX) return finish(leaseReport(false, "transferQueueUnavailable"));
    float priority = 1.0f;
    VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qci.queueFamilyIndex = family; qci.queueCount = 1; qci.pQueuePriorities = &priority;
    VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci.queueCreateInfoCount = 1; dci.pQueueCreateInfos = &qci;
    vr = vkCreateDevice(physical, &dci, nullptr, &device);
    if (vr != VK_SUCCESS) return finish(leaseReport(false, "vkCreateDevice"));
    vkGetDeviceQueue(device, family, 0, &queue);
    VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    pci.queueFamilyIndex = family;
    vr = vkCreateCommandPool(device, &pci, nullptr, &pool);
    if (vr != VK_SUCCESS) return finish(leaseReport(false, "vkCreateCommandPool"));

    cache = new peanuts::vulkan::GuestBufferCache(physical, device, 1024 * 1024);
    constexpr VkBufferUsageFlags usage =
        VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    std::array<uint8_t, 64> first{};
    std::array<uint8_t, 64> second{};
    first.fill(0x17);
    second.fill(0x28);
    peanuts::gpu::GuestGpuAllocationIdentity allocationIdentity{};
    allocationIdentity.memoryHandle = 0x870001;
    allocationIdentity.allocationGeneration = 1;
    allocationIdentity.allocationOffset = 0;
    allocationIdentity.size = first.size();

    // The same numeric handle/generation/offset can occur in two title
    // processes. The authenticated title-session namespace must keep their
    // Vulkan cache keys distinct while preserving exact equality within one
    // session.
    auto firstTitleIdentity = allocationIdentity;
    firstTitleIdentity.processNamespace = 0x1001;
    auto sameTitleIdentity = firstTitleIdentity;
    auto secondTitleIdentity = allocationIdentity;
    secondTitleIdentity.processNamespace = 0x1002;
    if (!firstTitleIdentity.valid() || !(firstTitleIdentity == sameTitleIdentity) ||
        firstTitleIdentity == secondTitleIdentity) {
        return finish(leaseReport(false, "titleSessionCacheNamespaceIsolation"));
    }
    bool hit = false;
    std::string error;
    size_t namespaceInvalidated = 0;
    if (!cache->acquireLease(firstTitleIdentity, 77, first.data(), first.size(),
                             usage, titleALease, hit, error) || !titleALease || hit ||
        !cache->acquireLease(secondTitleIdentity, 77, second.data(), second.size(),
                             usage, titleBLease, hit, error) || !titleBLease || hit ||
        cache->liveCount() != 2 ||
        !cache->invalidateAllocation(firstTitleIdentity, namespaceInvalidated, error) ||
        namespaceInvalidated != 1 || cache->liveCount() != 1 ||
        cache->retiredCount() != 1 ||
        !cache->acquireLease(secondTitleIdentity, 77, second.data(), second.size(),
                             usage, titleBHitLease, hit, error) ||
        !hit || titleBHitLease.get() != titleBLease.get()) {
        return finish(leaseReport(false, "titleNamespaceInvalidationIsolation", error.c_str()));
    }
    titleALease.reset();
    titleBHitLease.reset();
    titleBLease.reset();

    // Invalidating title A must not evict title B. Once isolation has been
    // demonstrated, invalidate title B explicitly before asserting that both
    // retired namespaces can be collected.
    size_t secondNamespaceInvalidated = 0;
    if (!cache->invalidateAllocation(secondTitleIdentity,
                                     secondNamespaceInvalidated, error) ||
        secondNamespaceInvalidated != 1) {
        return finish(leaseReport(false, "titleNamespaceInvalidationCleanup",
                                  error.c_str()));
    }
    if (cache->liveCount() != 0 || cache->retiredCount() != 2) {
        return finish(leaseReport(false, "titleNamespaceInvalidationCleanup",
                                  "bothTitleNamespacesWereNotRetired"));
    }

    cache->collect(0);
    if (cache->liveCount() != 0 || cache->retiredCount() != 0) {
        return finish(leaseReport(false, "titleNamespaceInvalidationCleanup",
                                  "retiredTitleNamespacesWereNotCollected"));
    }

    if (!cache->acquireLease(allocationIdentity, 1, first.data(), first.size(),
                             usage, oldLease, hit, error) || !oldLease || hit)
        return finish(leaseReport(false, "initialLease", error.c_str()));
    const VkBuffer oldBuffer = oldLease->buffer;

    for (size_t i = 0; i < commands.size(); ++i) {
        VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
        cai.commandPool = pool;
        cai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
        cai.commandBufferCount = 1;
        vr = vkAllocateCommandBuffers(device, &cai, &commands[i]);
        if (vr != VK_SUCCESS) return finish(leaseReport(false, "allocateCommandBuffer"));
        VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
        begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
        vr = vkBeginCommandBuffer(commands[i], &begin);
        if (vr != VK_SUCCESS) return finish(leaseReport(false, "beginCommandBuffer"));
        vkCmdFillBuffer(commands[i], oldBuffer, 0, 64, static_cast<uint32_t>(0x87000000u + i));
        vr = vkEndCommandBuffer(commands[i]);
        if (vr != VK_SUCCESS) return finish(leaseReport(false, "endCommandBuffer"));
        VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        vr = vkCreateFence(device, &fci, nullptr, &fences[i]);
        if (vr != VK_SUCCESS) return finish(leaseReport(false, "createFence"));
        submissionLeases[i] = oldLease;
        cache->markUsed(submissionLeases[i], i + 1);
        VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
        submit.commandBufferCount = 1;
        submit.pCommandBuffers = &commands[i];
        vr = vkQueueSubmit(queue, 1, &submit, fences[i]);
        if (vr != VK_SUCCESS) return finish(leaseReport(false, "queueSubmit"));
    }

    size_t invalidatedEntries = 0;
    if (!cache->invalidateAllocation(allocationIdentity, invalidatedEntries, error) ||
        invalidatedEntries != 1 || cache->liveCount() != 0 ||
        cache->retiredCount() != 1)
        return finish(leaseReport(false, "allocationGenerationRetirement", error.c_str()));

    auto nextGenerationIdentity = allocationIdentity;
    nextGenerationIdentity.allocationGeneration = 2;
    if (!cache->acquireLease(nextGenerationIdentity, 1, second.data(), second.size(),
                             usage, replacementLease, hit, error) ||
        !replacementLease || hit || replacementLease->buffer == oldBuffer ||
        cache->liveCount() != 1 || cache->retiredCount() != 1)
        return finish(leaseReport(false, "generationReallocation", error.c_str()));
    cache->collect(0);
    if (cache->retiredCount() != 1)
        return finish(leaseReport(false, "leaseDidNotPinRetiredRevision"));

    vr = vkWaitForFences(device, 1, &fences[0], VK_TRUE, 10000000000ULL);
    if (vr != VK_SUCCESS) return finish(leaseReport(false, "firstFenceWait"));
    submissionLeases[0].reset();
    cache->collect(1);
    if (cache->retiredCount() != 1)
        return finish(leaseReport(false, "secondSubmissionStillPinsBuffer"));

    vr = vkWaitForFences(device, 1, &fences[1], VK_TRUE, 10000000000ULL);
    if (vr != VK_SUCCESS) return finish(leaseReport(false, "secondFenceWait"));
    submissionLeases[1].reset();
    oldLease.reset();
    cache->collect(2);
    if (cache->retiredCount() != 0)
        return finish(leaseReport(false, "retiredLeaseNotCollected"));
    replacementLease.reset();
    cache->reset();
    if (cache->liveCount() != 0 || cache->retiredCount() != 0 ||
        cache->allocatedBytes() != 0)
        return finish(leaseReport(false, "finalCacheReset"));

    const std::string json =
        std::string("{\"ok\":true,\"stage\":\"complete\",\"deviceName\":\"") +
        properties.deviceName + "\",\"retainedRevisionLeases\":2,"
        "\"gpuSubmissionsUsingOldRevision\":2,\"revisionReplacedWhileLeased\":true,"
        "\"allocationGenerationInvalidation\":true,\"reallocatedGeneration\":2,"
        "\"retainedAfterFirstFence\":true,\"releasedAfterSecondFenceAndLeaseRelease\":true,"
        "\"retiredEntriesAfterCleanup\":0,\"allocatedBytesAfterCleanup\":0}";
    return finish(json);
}
