#include <jni.h>
#include <vulkan/vulkan.h>
#include "vulkan_guest_buffer_cache.h"
#include <array>
#include <cstdint>
#include <cstring>
#include <sstream>
#include <string>
#include <vector>

namespace {
std::string phase84Report(bool ok, const char* stage, const char* detail = "") {
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false") << ",\"stage\":\"" << stage << "\"";
    if (detail && *detail) out << ",\"detail\":\"" << detail << "\"";
    return out.str() + "}";
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestBufferCacheStressTest(
    JNIEnv* env, jobject) {
    VkInstance instance = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkCommandPool pool = VK_NULL_HANDLE;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    VkQueue queue = VK_NULL_HANDLE;
    peanuts::vulkan::GuestBufferCache* cache = nullptr;
    std::vector<VkFence> fences;
    auto finish = [&](const std::string& json) -> jstring {
        if (device != VK_NULL_HANDLE) vkDeviceWaitIdle(device);
        if (cache) { cache->reset(); delete cache; cache = nullptr; }
        if (device != VK_NULL_HANDLE) {
            for (VkFence f : fences) if (f != VK_NULL_HANDLE) vkDestroyFence(device, f, nullptr);
            if (pool != VK_NULL_HANDLE) vkDestroyCommandPool(device, pool, nullptr);
            vkDestroyDevice(device, nullptr);
        }
        if (instance != VK_NULL_HANDLE) vkDestroyInstance(instance, nullptr);
        return env->NewStringUTF(json.c_str());
    };
    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "Peanuts Phase 0.84 cache stress";
    app.apiVersion = VK_API_VERSION_1_0;
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    VkResult vr = vkCreateInstance(&ici, nullptr, &instance);
    if (vr != VK_SUCCESS) return finish(phase84Report(false, "vkCreateInstance"));
    uint32_t count = 0;
    vr = vkEnumeratePhysicalDevices(instance, &count, nullptr);
    if (vr != VK_SUCCESS || count == 0) return finish(phase84Report(false, "physicalDeviceUnavailable"));
    std::vector<VkPhysicalDevice> devices(count);
    vr = vkEnumeratePhysicalDevices(instance, &count, devices.data());
    if (vr != VK_SUCCESS) return finish(phase84Report(false, "enumeratePhysicalDevices"));
    physical = devices.front();
    VkPhysicalDeviceProperties properties{};
    vkGetPhysicalDeviceProperties(physical, &properties);
    uint32_t familyCount = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, nullptr);
    std::vector<VkQueueFamilyProperties> families(familyCount);
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, families.data());
    uint32_t family = UINT32_MAX;
    for (uint32_t i = 0; i < familyCount; ++i)
        if (families[i].queueCount && (families[i].queueFlags & VK_QUEUE_TRANSFER_BIT)) { family = i; break; }
    if (family == UINT32_MAX) return finish(phase84Report(false, "transferQueueUnavailable"));
    float priority = 1.0f;
    VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qci.queueFamilyIndex = family; qci.queueCount = 1; qci.pQueuePriorities = &priority;
    VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci.queueCreateInfoCount = 1; dci.pQueueCreateInfos = &qci;
    vr = vkCreateDevice(physical, &dci, nullptr, &device);
    if (vr != VK_SUCCESS) return finish(phase84Report(false, "vkCreateDevice"));
    vkGetDeviceQueue(device, family, 0, &queue);
    VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    pci.queueFamilyIndex = family;
    vr = vkCreateCommandPool(device, &pci, nullptr, &pool);
    if (vr != VK_SUCCESS) return finish(phase84Report(false, "vkCreateCommandPool"));
    cache = new peanuts::vulkan::GuestBufferCache(physical, device);
    constexpr VkBufferUsageFlags usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    constexpr uint64_t keys[] = {0x840001, 0x840002, 0x840003};
    std::array<std::array<uint8_t, 32>, 3> payloads{};
    std::array<VkBuffer, 3> oldBuffers{};
    std::array<uint64_t, 3> completedSerials{{1, 2, 3}};
    for (size_t i = 0; i < payloads.size(); ++i) {
        for (size_t j = 0; j < payloads[i].size(); ++j)
            payloads[i][j] = static_cast<uint8_t>((i + 1) * 31 + j);
        peanuts::vulkan::GuestBuffer* entry = nullptr;
        bool hit = false;
        std::string error;
        if (!cache->acquire(keys[i], 1, payloads[i].data(), payloads[i].size(),
                            usage, entry, hit, error) || !entry || hit)
            return finish(phase84Report(false, "initialAllocation", error.c_str()));
        oldBuffers[i] = entry->buffer;
        VkCommandBuffer cmd = VK_NULL_HANDLE;
        VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
        cai.commandPool = pool; cai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY; cai.commandBufferCount = 1;
        vr = vkAllocateCommandBuffers(device, &cai, &cmd);
        if (vr != VK_SUCCESS) return finish(phase84Report(false, "allocateCommandBuffer"));
        VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
        begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
        vr = vkBeginCommandBuffer(cmd, &begin);
        if (vr != VK_SUCCESS) return finish(phase84Report(false, "beginCommandBuffer"));
        vkCmdFillBuffer(cmd, oldBuffers[i], 0, 32, static_cast<uint32_t>(0x84000000u + i));
        vr = vkEndCommandBuffer(cmd);
        if (vr != VK_SUCCESS) return finish(phase84Report(false, "endCommandBuffer"));
        VkFence fence = VK_NULL_HANDLE;
        VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        vr = vkCreateFence(device, &fci, nullptr, &fence);
        if (vr != VK_SUCCESS) return finish(phase84Report(false, "createFence"));
        fences.push_back(fence);
        VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
        submit.commandBufferCount = 1; submit.pCommandBuffers = &cmd;
        vr = vkQueueSubmit(queue, 1, &submit, fence);
        if (vr != VK_SUCCESS) return finish(phase84Report(false, "queueSubmit"));
        cache->markUsed(keys[i], usage, completedSerials[i]);
    }
    // Revisions are replaced while their original buffers have queued GPU work.
    for (size_t i = 0; i < keys->size(); ++i) { (void)i; }
    size_t retiredExpected = 0;
    for (size_t i = 0; i < 3; ++i) {
        std::array<uint8_t, 32> revised{};
        revised.fill(static_cast<uint8_t>(0xA0 + i));
        peanuts::vulkan::GuestBuffer* replacement = nullptr;
        bool hit = false;
        std::string error;
        if (!cache->acquire(keys[i], 2, revised.data(), revised.size(), usage,
                            replacement, hit, error) || !replacement || hit ||
            replacement->buffer == oldBuffers[i])
            return finish(phase84Report(false, "revisionReplacement", error.c_str()));
        ++retiredExpected;
        if (cache->retiredCount() != retiredExpected)
            return finish(phase84Report(false, "retiredCountAfterReplacement"));
    }
    // Exercise rapid revision churn on one allocation; the intermediate revision
    // was never submitted, so it is safe to reclaim once collect advances.
    std::array<uint8_t, 32> churn{};
    churn.fill(0xD4);
    peanuts::vulkan::GuestBuffer* churned = nullptr;
    bool hit = false;
    std::string error;
    if (!cache->acquire(keys[0], 3, churn.data(), churn.size(), usage, churned, hit, error) ||
        !churned || hit || cache->retiredCount() != 4)
        return finish(phase84Report(false, "rapidRevisionChurn", error.c_str()));
    cache->collect(1);
    if (cache->retiredCount() != 3)
        return finish(phase84Report(false, "serialOneCollection"));
    vr = vkWaitForFences(device, 1, &fences[0], VK_TRUE, 10000000000ULL);
    if (vr != VK_SUCCESS) return finish(phase84Report(false, "waitFenceOne"));
    cache->collect(1);
    if (cache->retiredCount() != 3)
        return finish(phase84Report(false, "serialOneRetirementInvariant"));
    vr = vkWaitForFences(device, 1, &fences[1], VK_TRUE, 10000000000ULL);
    if (vr != VK_SUCCESS) return finish(phase84Report(false, "waitFenceTwo"));
    cache->collect(2);
    if (cache->retiredCount() != 1)
        return finish(phase84Report(false, "serialTwoCollection"));
    vr = vkWaitForFences(device, 1, &fences[2], VK_TRUE, 10000000000ULL);
    if (vr != VK_SUCCESS) return finish(phase84Report(false, "waitFenceThree"));
    cache->collect(3);
    if (cache->retiredCount() != 0 || cache->liveCount() != 3)
        return finish(phase84Report(false, "serialThreeCollection"));
    // A recycled guest allocation gets a new generation-qualified cache key.
    std::array<uint8_t, 32> recycled{};
    recycled.fill(0x5E);
    peanuts::vulkan::GuestBuffer* generationTwo = nullptr;
    if (!cache->acquire(0x840101, 1, recycled.data(), recycled.size(), usage,
                        generationTwo, hit, error) || !generationTwo || hit ||
        cache->liveCount() != 4)
        return finish(phase84Report(false, "allocationGenerationReuse", error.c_str()));
    const std::string json =
        std::string("{\"ok\":true,\"stage\":\"complete\",\"deviceName\":\"") +
        properties.deviceName + "\",\"allocations\":4,\"revisionReplacements\":4,"
        "\"inFlightSubmissions\":3,\"rapidRevisionChurn\":true,"
        "\"retirementSerials\":[1,2,3],\"serialOneCollectedIndependently\":true,"
        "\"serialTwoCollectedIndependently\":true,\"serialThreeCollectedIndependently\":true,"
        "\"generationQualifiedReuse\":true,\"liveEntriesAfterTest\":4,\"retiredEntriesAfterTest\":0}";
    return finish(json);
}
