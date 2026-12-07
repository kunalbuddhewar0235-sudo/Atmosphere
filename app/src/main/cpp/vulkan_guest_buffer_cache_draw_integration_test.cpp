#include <jni.h>
#include <vulkan/vulkan.h>
#include "vulkan_guest_buffer_cache.h"
#include "vulkan_draw_recorder.h"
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
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestBufferDrawIntegrationTest(
    JNIEnv* env, jobject) {
    VkInstance instance = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    VkQueue queue = VK_NULL_HANDLE;
    VkCommandPool pool = VK_NULL_HANDLE;
    peanuts::vulkan::GuestBufferCache* cache = nullptr;
    peanuts::vulkan::GuestBufferLease oldLease;
    peanuts::vulkan::GuestBufferLease replacementLease;
    peanuts::vulkan::GuestBufferLease indexLease;
    peanuts::vulkan::GuestBufferLease indexReplacementLease;
    peanuts::vulkan::DrawRecordingReport drawReport;
    std::array<peanuts::vulkan::GuestBufferLease, 2> submissionLeases{};
    std::array<VkFence, 2> fences{{VK_NULL_HANDLE, VK_NULL_HANDLE}};
    std::array<VkCommandBuffer, 2> commands{{VK_NULL_HANDLE, VK_NULL_HANDLE}};
    auto finish = [&](const std::string& json) -> jstring {
        if (device != VK_NULL_HANDLE) vkDeviceWaitIdle(device);
        for (auto& lease : submissionLeases) lease.reset();
        oldLease.reset();
        replacementLease.reset();
        indexLease.reset();
        indexReplacementLease.reset();
        drawReport.retainedBufferLeases.clear();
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
    bool hit = false;
    std::string error;
    if (!cache->acquireLease(0x890001, 1, first.data(), first.size(),
                             usage, oldLease, hit, error) || !oldLease || hit)
        return finish(leaseReport(false, "initialLease", error.c_str()));
    const VkBuffer oldBuffer = oldLease->buffer;
    std::array<uint8_t, 64> indexBytes{};
    indexBytes.fill(0x39);
    if (!cache->acquireLease(0x890002, 1, indexBytes.data(), indexBytes.size(),
                             usage, indexLease, hit, error) || !indexLease || hit)
        return finish(leaseReport(false, "initialIndexLease", error.c_str()));
    const VkBuffer oldIndexBuffer = indexLease->buffer;
    drawReport.retainedBufferLeases.push_back(oldLease);
    drawReport.retainedBufferLeases.push_back(indexLease);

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
        vkCmdFillBuffer(commands[i], oldBuffer, 0, 64, static_cast<uint32_t>(0x89000000u + i));
        vkCmdFillBuffer(commands[i], oldIndexBuffer, 0, 64, static_cast<uint32_t>(0x89100000u + i));
        vr = vkEndCommandBuffer(commands[i]);
        if (vr != VK_SUCCESS) return finish(leaseReport(false, "endCommandBuffer"));
        VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        vr = vkCreateFence(device, &fci, nullptr, &fences[i]);
        if (vr != VK_SUCCESS) return finish(leaseReport(false, "createFence"));
        submissionLeases[i] = oldLease;
        cache->markUsed(submissionLeases[i], i + 1);
        peanuts::vulkan::markDrawSubmissionUsed(*cache, drawReport, i + 1);
        VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
        submit.commandBufferCount = 1;
        submit.pCommandBuffers = &commands[i];
        vr = vkQueueSubmit(queue, 1, &submit, fences[i]);
        if (vr != VK_SUCCESS) return finish(leaseReport(false, "queueSubmit"));
    }

    if (!cache->acquireLease(0x890001, 2, second.data(), second.size(),
                             usage, replacementLease, hit, error) ||
        !replacementLease || hit || replacementLease->buffer == oldBuffer)
        return finish(leaseReport(false, "vertexRevisionReplacement", error.c_str()));
    if (!cache->acquireLease(0x890002, 2, second.data(), second.size(),
                             usage, indexReplacementLease, hit, error) ||
        !indexReplacementLease || hit || indexReplacementLease->buffer == oldIndexBuffer ||
        cache->retiredCount() != 2)
        return finish(leaseReport(false, "indexRevisionReplacement", error.c_str()));
    cache->collect(0);
    if (cache->retiredCount() != 2)
        return finish(leaseReport(false, "drawReportDidNotPinRetiredRevisions"));

    vr = vkWaitForFences(device, 1, &fences[0], VK_TRUE, 10000000000ULL);
    if (vr != VK_SUCCESS) return finish(leaseReport(false, "firstFenceWait"));
    submissionLeases[0].reset();
    cache->collect(1);
    if (cache->retiredCount() != 2)
        return finish(leaseReport(false, "secondSubmissionStillPinsBuffers"));

    vr = vkWaitForFences(device, 1, &fences[1], VK_TRUE, 10000000000ULL);
    if (vr != VK_SUCCESS) return finish(leaseReport(false, "secondFenceWait"));
    submissionLeases[1].reset();
    oldLease.reset();
    indexLease.reset();
    drawReport.retainedBufferLeases.clear();
    cache->collect(2);
    if (cache->retiredCount() != 0)
        return finish(leaseReport(false, "retiredLeaseNotCollected"));
    replacementLease.reset();
    indexReplacementLease.reset();
    cache->reset();
    if (cache->liveCount() != 0 || cache->retiredCount() != 0 ||
        cache->allocatedBytes() != 0)
        return finish(leaseReport(false, "finalCacheReset"));

    const std::string json =
        std::string("{\"ok\":true,\"stage\":\"complete\",\"deviceName\":\"") +
        properties.deviceName + "\",\"retainedDrawBufferLeases\":2,"
        "\"gpuSubmissionsUsingLeasedVertexAndIndexBuffers\":2,\"vertexAndIndexRevisionsReplacedWhileLeased\":true,"
        "\"retainedAfterFirstFence\":true,\"releasedAfterSecondFenceAndDrawReportRelease\":true,"
        "\"retiredEntriesAfterCleanup\":0,\"allocatedBytesAfterCleanup\":0}";
    return finish(json);
}
