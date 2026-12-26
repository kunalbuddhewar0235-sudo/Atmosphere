#include <jni.h>
#include <vulkan/vulkan.h>
#include "vulkan_guest_buffer_cache.h"
#include <array>
#include <cstdint>
#include <string>
#include <vector>

namespace {
std::string capacityReport(bool ok, const char* stage, const char* detail = "") {
    std::string out = std::string("{\"ok\":") + (ok ? "true" : "false") +
        ",\"stage\":\"" + stage + "\"";
    if (detail && *detail) out += std::string(",\"detail\":\"") + detail + "\"";
    return out + "}";
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestBufferCacheCapacityTest(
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
    app.pApplicationName = "Peanuts Phase 0.85 cache capacity";
    app.apiVersion = VK_API_VERSION_1_0;
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    VkResult vr = vkCreateInstance(&ici, nullptr, &instance);
    if (vr != VK_SUCCESS) return finish(capacityReport(false, "vkCreateInstance"));
    uint32_t count = 0;
    vr = vkEnumeratePhysicalDevices(instance, &count, nullptr);
    if (vr != VK_SUCCESS || count == 0) return finish(capacityReport(false, "physicalDeviceUnavailable"));
    std::vector<VkPhysicalDevice> devices(count);
    vr = vkEnumeratePhysicalDevices(instance, &count, devices.data());
    if (vr != VK_SUCCESS) return finish(capacityReport(false, "enumeratePhysicalDevices"));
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
    if (family == UINT32_MAX) return finish(capacityReport(false, "transferQueueUnavailable"));
    float priority = 1.0f;
    VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qci.queueFamilyIndex = family; qci.queueCount = 1; qci.pQueuePriorities = &priority;
    VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci.queueCreateInfoCount = 1; dci.pQueueCreateInfos = &qci;
    vr = vkCreateDevice(physical, &dci, nullptr, &device);
    if (vr != VK_SUCCESS) return finish(capacityReport(false, "vkCreateDevice"));

    constexpr uint64_t budget = 4096;
    constexpr VkBufferUsageFlags usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    std::array<uint8_t, 1024> bytes{};
    bytes.fill(0x5A);
    cache = new peanuts::vulkan::GuestBufferCache(physical, device, budget);
    for (uint64_t i = 0; i < 4; ++i) {
        peanuts::vulkan::GuestBuffer* entry = nullptr;
        bool hit = false;
        std::string error;
        if (!cache->acquire(0x850000 + i, 1, bytes.data(), bytes.size(), usage, entry, hit, error) ||
            !entry || hit || cache->allocatedBytes() != (i + 1) * bytes.size())
            return finish(capacityReport(false, "fillCapacity", error.c_str()));
    }
    peanuts::vulkan::GuestBuffer* overflow = nullptr;
    bool hit = false;
    std::string error;
    if (cache->acquire(0x850099, 1, bytes.data(), bytes.size(), usage, overflow, hit, error) ||
        overflow != nullptr || error != "guestBufferCacheCapacityExceeded" ||
        cache->allocatedBytes() != budget || cache->liveCount() != 4)
        return finish(capacityReport(false, "capacityLimitNotEnforced", error.c_str()));

    constexpr uint32_t cycles = 12;
    for (uint32_t cycle = 0; cycle < cycles; ++cycle) {
        cache->reset();
        if (cache->liveCount() != 0 || cache->retiredCount() != 0 || cache->allocatedBytes() != 0)
            return finish(capacityReport(false, "resetDidNotReleaseAccounting"));
        peanuts::vulkan::GuestBuffer* entry = nullptr;
        hit = false;
        error.clear();
        if (!cache->acquire(0x851000 + cycle, 1, bytes.data(), bytes.size(), usage, entry, hit, error) ||
            !entry || hit || cache->allocatedBytes() != bytes.size())
            return finish(capacityReport(false, "allocationAfterReset", error.c_str()));
    }
    cache->reset();
    if (cache->allocatedBytes() != 0 || cache->liveCount() != 0 || cache->retiredCount() != 0)
        return finish(capacityReport(false, "finalCleanup"));

    // The old Rust GPU context clamp rejected budgets above 1 GiB even when
    // the owning Application pool had more headroom. Explicit budgets now
    // scale up to the Switch guest's 4 GiB DRAM ceiling.
    delete cache;
    constexpr uint64_t largeBudget = 1280ULL * 1024ULL * 1024ULL;
    cache = new peanuts::vulkan::GuestBufferCache(physical, device, largeBudget);
    if (!cache->rustMemoryEnabled() || cache->maxBytes() != largeBudget)
        return finish(capacityReport(false, "greaterThanOneGiBBudgetRejected"));
    if (!cache->reset())
        return finish(capacityReport(false, "largeBudgetResetFailed"));

    const std::string json =
        std::string("{\"ok\":true,\"stage\":\"complete\",\"deviceName\":\"") +
        properties.deviceName + "\",\"capacityBytes\":4096,\"capacityFillAllocations\":4,"
        "\"capacityOverflowRejected\":true,\"overflowDidNotAllocate\":true,"
        "\"repeatedAllocationReleaseCycles\":12,\"accountingReturnedToZero\":true,"
        "\"finalLiveEntries\":0,\"finalRetiredEntries\":0,\"finalAllocatedBytes\":0,\"greaterThanOneGiBBudgetAccepted\":true}";
    return finish(json);
}
