#include <jni.h>
#include <vulkan/vulkan.h>
#include "vulkan_guest_buffer_cache.h"
#include <array>
#include <cstdint>
#include <cstring>
#include <new>
#include <sstream>
#include <string>
#include <vector>

namespace {
std::string report(bool ok, const char* stage, const char* detail = "") {
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\"";
    if (detail && *detail) out << ",\"detail\":\"" << detail << "\"";
    return out.str() + "}";
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestBufferCacheDeviceTest(
    JNIEnv* env, jobject) {
    VkInstance instance = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkCommandPool pool = VK_NULL_HANDLE;
    VkFence fence = VK_NULL_HANDLE;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    VkQueue queue = VK_NULL_HANDLE;
    peanuts::vulkan::GuestBufferCache* cachePtr = nullptr;
    std::string stage = "instance";
    std::string failure;
    auto finish = [&](bool ok, const std::string& json) -> jstring {
        if (device != VK_NULL_HANDLE) vkDeviceWaitIdle(device);
        if (cachePtr) { cachePtr->reset(); delete cachePtr; cachePtr = nullptr; }
        if (device != VK_NULL_HANDLE) {
            if (fence != VK_NULL_HANDLE) vkDestroyFence(device, fence, nullptr);
            if (pool != VK_NULL_HANDLE) vkDestroyCommandPool(device, pool, nullptr);
            vkDestroyDevice(device, nullptr);
        }
        if (instance != VK_NULL_HANDLE) vkDestroyInstance(instance, nullptr);
        (void)ok;
        return env->NewStringUTF(json.c_str());
    };

    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "Peanuts guest buffer cache device test";
    app.apiVersion = VK_API_VERSION_1_0;
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    VkResult vr = vkCreateInstance(&ici, nullptr, &instance);
    if (vr != VK_SUCCESS) return finish(false, report(false, "vkCreateInstance"));
    uint32_t physicalCount = 0;
    vr = vkEnumeratePhysicalDevices(instance, &physicalCount, nullptr);
    if (vr != VK_SUCCESS || physicalCount == 0)
        return finish(false, report(false, "vkEnumeratePhysicalDevices"));
    std::vector<VkPhysicalDevice> physicals;
    try {
        physicals.resize(physicalCount);
    } catch (const std::bad_alloc&) {
        return finish(false, report(false, "physicalDeviceMetadataAllocationFailed"));
    }
    vr = vkEnumeratePhysicalDevices(instance, &physicalCount, physicals.data());
    if (vr != VK_SUCCESS) return finish(false, report(false, "enumeratePhysicalDevices"));
    physical = physicals.front();
    VkPhysicalDeviceProperties properties{};
    vkGetPhysicalDeviceProperties(physical, &properties);
    uint32_t familyCount = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, nullptr);
    std::vector<VkQueueFamilyProperties> families;
    try {
        families.resize(familyCount);
    } catch (const std::bad_alloc&) {
        return finish(false, report(false, "queueFamilyMetadataAllocationFailed"));
    }
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, families.data());
    uint32_t family = UINT32_MAX;
    for (uint32_t i = 0; i < familyCount; ++i) {
        if (families[i].queueCount && (families[i].queueFlags & VK_QUEUE_TRANSFER_BIT)) {
            family = i; break;
        }
    }
    if (family == UINT32_MAX) return finish(false, report(false, "transferQueueUnavailable"));
    float priority = 1.0f;
    VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qci.queueFamilyIndex = family; qci.queueCount = 1; qci.pQueuePriorities = &priority;
    VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci.queueCreateInfoCount = 1; dci.pQueueCreateInfos = &qci;
    vr = vkCreateDevice(physical, &dci, nullptr, &device);
    if (vr != VK_SUCCESS) return finish(false, report(false, "vkCreateDevice"));
    vkGetDeviceQueue(device, family, 0, &queue);

    stage = "cacheUpload";
    try {
        cachePtr = new peanuts::vulkan::GuestBufferCache(instance, physical, device);
    } catch (const std::bad_alloc&) {
        return finish(false, report(false, "guestBufferCacheConstructionAllocationFailed"));
    }
    constexpr VkBufferUsageFlags usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    const std::array<uint8_t, 16> first{{1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16}};
    const std::array<uint8_t, 16> second{{16,15,14,13,12,11,10,9,8,7,6,5,4,3,2,1}};
    peanuts::vulkan::GuestBuffer* initial = nullptr;
    bool hit = false;
    if (!cachePtr->rustMemoryEnabled())
        return finish(false, report(false, "rustMemoryContextUnavailable"));

    stage = "vulkanAllocationFailureInjection";
    const std::array<uint32_t, 6> allocationFailpoints{{
        PEANUTS_RUST_GPU_FAIL_CREATE_BUFFER,
        PEANUTS_RUST_GPU_FAIL_ALLOCATE_MEMORY,
        PEANUTS_RUST_GPU_FAIL_MAP_MEMORY,
        PEANUTS_RUST_GPU_FAIL_MAPPED_BLOCK_READY,
        PEANUTS_RUST_GPU_FAIL_BIND_BUFFER_MEMORY,
        PEANUTS_RUST_GPU_FAIL_UPLOAD_FLUSH,
    }};
    uint32_t allocationFailureStagesPassed = 0;
    for (size_t index = 0; index < allocationFailpoints.size(); ++index) {
        std::string injectionError;
        if (!cachePtr->injectRustAllocationFailureForTesting(
                allocationFailpoints[index], injectionError))
            return finish(false, report(false, "armVulkanAllocationFailure", injectionError.c_str()));

        const size_t liveBefore = cachePtr->liveCount();
        const size_t retiredBefore = cachePtr->retiredCount();
        const uint64_t bytesBefore = cachePtr->allocatedBytes();
        peanuts::vulkan::GuestBuffer* rejectedCandidate = nullptr;
        bool rejectedAsCacheHit = false;
        failure.clear();
        const bool unexpectedlyPublished = cachePtr->acquire(
            0x831000ULL + static_cast<uint64_t>(index), 1,
            first.data(), first.size(), usage,
            rejectedCandidate, rejectedAsCacheHit, failure);
        if (unexpectedlyPublished || rejectedCandidate != nullptr || rejectedAsCacheHit ||
            failure.find("guestBufferCacheRustAllocationFailed:") == std::string::npos ||
            cachePtr->liveCount() != liveBefore ||
            cachePtr->retiredCount() != retiredBefore ||
            cachePtr->allocatedBytes() != bytesBefore) {
            return finish(false, report(false, "vulkanAllocationFailureRollbackInvariant", failure.c_str()));
        }
        ++allocationFailureStagesPassed;
    }
    if (allocationFailureStagesPassed != allocationFailpoints.size())
        return finish(false, report(false, "vulkanAllocationFailureStagesIncomplete"));

    stage = "rustVulkanPoolReclamationAfterInjectedFailures";
    std::string rustPoolReclamationReport;
    if (!cachePtr->runRustMemoryReclamationTest(rustPoolReclamationReport, failure))
        return finish(false, report(false, "rustVulkanPoolReclamationAfterFailure", failure.c_str()));

    if (!cachePtr->acquire(0x830001, 1, first.data(), first.size(), usage, initial, hit, failure))
        return finish(false, report(false, "initialUpload", failure.c_str()));
    if (!initial || hit || initial->memory != VK_NULL_HANDLE || !initial->rustOwned ||
        cachePtr->liveCount() != 1 || cachePtr->misses() != 1)
        return finish(false, report(false, "initialUploadContract"));
    std::vector<uint8_t> initialReadback;
    if (!cachePtr->readCpuSnapshot(*initial, 0, initialReadback, failure))
        return finish(false, report(false, "initialRustReadback", failure.c_str()));
    const bool initialBytesMatch =
        initialReadback.size() == first.size() &&
        std::memcmp(initialReadback.data(), first.data(), first.size()) == 0;
    if (!initialBytesMatch)
        return finish(false, report(false, "initialUploadBytesMismatch"));

    stage = "cacheHit";
    peanuts::vulkan::GuestBuffer* reused = nullptr;
    if (!cachePtr->acquire(0x830001, 1, first.data(), first.size(), usage, reused, hit, failure) ||
        !hit || reused != initial || cachePtr->hits() != 1)
        return finish(false, report(false, "unchangedRevisionCacheHit", failure.c_str()));

    const VkBuffer oldBuffer = initial->buffer;
    stage = "gpuSubmission";
    VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    pci.queueFamilyIndex = family;
    vr = vkCreateCommandPool(device, &pci, nullptr, &pool);
    if (vr != VK_SUCCESS) return finish(false, report(false, "vkCreateCommandPool"));
    VkCommandBuffer cmd = VK_NULL_HANDLE;
    VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    cai.commandPool = pool; cai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY; cai.commandBufferCount = 1;
    vr = vkAllocateCommandBuffers(device, &cai, &cmd);
    if (vr != VK_SUCCESS) return finish(false, report(false, "vkAllocateCommandBuffers"));
    VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    vr = vkBeginCommandBuffer(cmd, &begin);
    if (vr != VK_SUCCESS) return finish(false, report(false, "vkBeginCommandBuffer"));
    vkCmdFillBuffer(cmd, oldBuffer, 0, 16, 0xA1B2C3D4u);
    vr = vkEndCommandBuffer(cmd);
    if (vr != VK_SUCCESS) return finish(false, report(false, "vkEndCommandBuffer"));
    VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    vr = vkCreateFence(device, &fci, nullptr, &fence);
    if (vr != VK_SUCCESS) return finish(false, report(false, "vkCreateFence"));
    VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
    submit.commandBufferCount = 1; submit.pCommandBuffers = &cmd;
    vr = vkQueueSubmit(queue, 1, &submit, fence);
    if (vr != VK_SUCCESS) return finish(false, report(false, "vkQueueSubmit"));
    cachePtr->markUsed(0x830001, usage, 1);

    stage = "revisionReplacement";
    peanuts::vulkan::GuestBuffer* replacement = nullptr;
    if (!cachePtr->acquire(0x830001, 2, second.data(), second.size(), usage,
                           replacement, hit, failure) || hit || !replacement ||
        replacement->buffer == oldBuffer || cachePtr->liveCount() != 1 ||
        cachePtr->retiredCount() != 1 || cachePtr->misses() != 2)
        return finish(false, report(false, "revisionReplacement", failure.c_str()));
    cachePtr->collect(0);
    const bool retainedBeforeFence = cachePtr->retiredCount() == 1;
    if (!retainedBeforeFence) return finish(false, report(false, "retiredResourceReleasedBeforeFence"));
    std::vector<uint8_t> replacementReadback;
    if (!cachePtr->readCpuSnapshot(*replacement, 0, replacementReadback, failure))
        return finish(false, report(false, "replacementRustReadback", failure.c_str()));
    const bool replacementBytesMatch =
        replacementReadback.size() == second.size() &&
        std::memcmp(replacementReadback.data(), second.data(), second.size()) == 0;
    if (!replacementBytesMatch)
        return finish(false, report(false, "replacementBytesMismatch"));

    stage = "fenceCompletion";
    vr = vkWaitForFences(device, 1, &fence, VK_TRUE, 10000000000ULL);
    if (vr != VK_SUCCESS) return finish(false, report(false, "vkWaitForFences"));
    cachePtr->collect(1);
    const bool releasedAfterFence = cachePtr->retiredCount() == 0;
    if (!releasedAfterFence) return finish(false, report(false, "retiredResourceNotCollectedAfterFence"));

    stage = "rustContextResetAndReinitialize";
    if (!cachePtr->reset() || cachePtr->rustMemoryEnabled())
        return finish(false, report(false, "rustContextDidNotReset"));
    peanuts::vulkan::GuestBuffer* nextEpoch = nullptr;
    if (!cachePtr->acquire(0x830002, 1, second.data(), second.size(), usage,
                           nextEpoch, hit, failure) || hit || !nextEpoch ||
        !nextEpoch->rustOwned || !cachePtr->rustMemoryEnabled())
        return finish(false, report(false, "rustContextDidNotReinitialize", failure.c_str()));
    std::vector<uint8_t> nextEpochReadback;
    if (!cachePtr->readCpuSnapshot(*nextEpoch, 0, nextEpochReadback, failure) ||
        nextEpochReadback.size() != second.size() ||
        std::memcmp(nextEpochReadback.data(), second.data(), second.size()) != 0)
        return finish(false, report(false, "nextEpochRustReadback", failure.c_str()));

    const std::string json =
        std::string("{\"ok\":true,\"stage\":\"complete\",\"deviceName\":\"") +
        properties.deviceName + "\",\"initialUploadBytes\":16,\"unchangedRevisionCacheHit\":true,"
        "\"revisionReplacement\":true,\"gpuReferencedOldBuffer\":true,"
        "\"retiredBeforeFence\":true,\"releasedAfterFence\":true,"
        "\"rustOwnedBuffers\":true,\"rustContextReinitialized\":true,"
        "\"rustSubmissionFailures\":"
        + std::to_string(cachePtr->rustSubmissionFailures()) + ","
        "\"cacheHitsBeforeReset\":1,\"cacheMissesBeforeReset\":2,\"liveEntriesBeforeReset\":1,"
        "\"retiredEntriesAfterFence\":0,\"submissionFence\":\"passed\","
        "\"vulkanAllocationFailureInjection\":{\"stagesRequested\":6,\"stagesPassed\":"
        + std::to_string(allocationFailureStagesPassed) +
        ",\"rollbackVerified\":true,\"cacheAccountingUnchanged\":true}}";
    const std::string completedJson =
        json.substr(0, json.size() - 1) +
        ",\"rustVulkanPoolReclamation\":" + rustPoolReclamationReport + "}";
    return finish(true, completedJson);
}
