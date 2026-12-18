#include "vulkan_guest_buffer_bridge.h"
#include <cstring>
#include <limits>

namespace peanuts::vulkan {
namespace {
bool findMemoryType(VkPhysicalDevice physicalDevice, uint32_t bits,
                    VkMemoryPropertyFlags required, uint32_t& index,
                    VkMemoryPropertyFlags& selectedFlags) {
    VkPhysicalDeviceMemoryProperties properties{};
    vkGetPhysicalDeviceMemoryProperties(physicalDevice, &properties);

    uint32_t bestIndex = UINT32_MAX;
    uint32_t bestScore = 0;
    VkMemoryPropertyFlags bestFlags = 0;
    for (uint32_t i = 0; i < properties.memoryTypeCount; ++i) {
        if ((bits & (1u << i)) == 0) continue;
        const VkMemoryPropertyFlags flags = properties.memoryTypes[i].propertyFlags;
        if ((flags & required) != required) continue;

        // On UMA devices such as Adreno, prefer memory that is both directly
        // mappable by the CPU and device-local. Coherent memory is preferred
        // next; non-coherent host-visible memory remains a valid fallback.
        const uint32_t score =
            ((flags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) ? 2u : 0u) +
            ((flags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) ? 1u : 0u);
        if (bestIndex == UINT32_MAX || score > bestScore) {
            bestIndex = i;
            bestScore = score;
            bestFlags = flags;
        }
    }
    if (bestIndex == UINT32_MAX) return false;
    index = bestIndex;
    selectedFlags = bestFlags;
    return true;
}
}

bool uploadGuestBuffer(VkPhysicalDevice physicalDevice, VkDevice device,
                       const uint8_t* bytes, VkDeviceSize size,
                       VkBufferUsageFlags usage, GuestBuffer& output,
                       std::string& error) {
    return uploadGuestBuffer(physicalDevice, device, bytes, size, usage,
                             output, error, nullptr, nullptr);
}

bool uploadGuestBuffer(VkPhysicalDevice physicalDevice, VkDevice device,
                       const uint8_t* bytes, VkDeviceSize size,
                       VkBufferUsageFlags usage, GuestBuffer& output,
                       std::string& error,
                       GuestBufferAllocationPreflight preflight,
                       void* preflightContext) {
    error.clear();
    if (physicalDevice == VK_NULL_HANDLE || device == VK_NULL_HANDLE ||
        bytes == nullptr || size == 0 || usage == 0 ||
        size > static_cast<VkDeviceSize>(std::numeric_limits<size_t>::max())) {
        error = "invalidGuestBufferUploadRequest";
        return false;
    }
    // This API transfers ownership through an output parameter. Replacing a
    // populated output would orphan its previous VkBuffer/VkDeviceMemory pair.
    if (output.buffer != VK_NULL_HANDLE || output.memory != VK_NULL_HANDLE ||
        output.size != 0) {
        error = "guestBufferOutputNotEmpty";
        return false;
    }
    GuestBuffer candidate{};
    VkBufferCreateInfo create{};
    create.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO;
    create.size = size;
    create.usage = usage;
    create.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    VkResult result = vkCreateBuffer(device, &create, nullptr, &candidate.buffer);
    if (result != VK_SUCCESS) {
        error = "vkCreateBuffer:" + std::to_string(result);
        return false;
    }
    VkMemoryRequirements requirements{};
    vkGetBufferMemoryRequirements(device, candidate.buffer, &requirements);
    if (requirements.size == 0) {
        error = "guestBufferInvalidMemoryRequirements";
        destroyGuestBuffer(device, candidate);
        return false;
    }
    uint32_t memoryType = 0;
    VkMemoryPropertyFlags memoryFlags = 0;
    if (!findMemoryType(physicalDevice, requirements.memoryTypeBits,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, memoryType, memoryFlags)) {
        error = "hostVisibleMemoryUnavailable";
        destroyGuestBuffer(device, candidate);
        return false;
    }
    // Ask the owning cache to reclaim safe old allocations before requesting
    // backing VkDeviceMemory. This avoids an avoidable peak and lets the cache
    // recover from device-memory pressure before vkAllocateMemory can fail.
    if (preflight != nullptr &&
        !preflight(preflightContext, static_cast<uint64_t>(requirements.size), error)) {
        if (error.empty()) error = "guestBufferAllocationPreflightFailed";
        destroyGuestBuffer(device, candidate);
        return false;
    }

    VkMemoryAllocateInfo allocation{};
    allocation.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    allocation.allocationSize = requirements.size;
    allocation.memoryTypeIndex = memoryType;
    result = vkAllocateMemory(device, &allocation, nullptr, &candidate.memory);
    if (result == VK_SUCCESS)
        result = vkBindBufferMemory(device, candidate.buffer, candidate.memory, 0);
    if (result != VK_SUCCESS) {
        error = "guestBufferMemory:" + std::to_string(result);
        destroyGuestBuffer(device, candidate);
        return false;
    }

    // Map the complete Vulkan allocation so a whole-allocation flush is valid
    // even when the selected host-visible memory type is not coherent.
    void* mapped = nullptr;
    result = vkMapMemory(device, candidate.memory, 0, requirements.size, 0, &mapped);
    if (result != VK_SUCCESS) {
        error = "vkMapMemory:" + std::to_string(result);
        destroyGuestBuffer(device, candidate);
        return false;
    }
    std::memcpy(mapped, bytes, static_cast<size_t>(size));
    if ((memoryFlags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) == 0) {
        VkMappedMemoryRange range{};
        range.sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE;
        range.memory = candidate.memory;
        range.offset = 0;
        range.size = VK_WHOLE_SIZE;
        result = vkFlushMappedMemoryRanges(device, 1, &range);
    }
    vkUnmapMemory(device, candidate.memory);
    if (result != VK_SUCCESS) {
        error = "vkFlushMappedMemoryRanges:" + std::to_string(result);
        destroyGuestBuffer(device, candidate);
        return false;
    }

    candidate.size = size;
    candidate.allocationSize = requirements.size;
    output = candidate;
    return true;
}

void destroyGuestBuffer(VkDevice device, GuestBuffer& buffer) {
    if (device != VK_NULL_HANDLE) {
        if (buffer.buffer != VK_NULL_HANDLE) vkDestroyBuffer(device, buffer.buffer, nullptr);
        if (buffer.memory != VK_NULL_HANDLE) vkFreeMemory(device, buffer.memory, nullptr);
    }
    buffer = {};
}
} // namespace peanuts::vulkan
