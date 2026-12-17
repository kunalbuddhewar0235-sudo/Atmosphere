#include "vulkan_guest_buffer_bridge.h"
#include <cstring>
#include <limits>

namespace peanuts::vulkan {
namespace {
bool findMemoryType(VkPhysicalDevice physicalDevice, uint32_t bits,
                    VkMemoryPropertyFlags required, uint32_t& index) {
    VkPhysicalDeviceMemoryProperties properties{};
    vkGetPhysicalDeviceMemoryProperties(physicalDevice, &properties);
    for (uint32_t i = 0; i < properties.memoryTypeCount; ++i) {
        if ((bits & (1u << i)) != 0 &&
            (properties.memoryTypes[i].propertyFlags & required) == required) {
            index = i;
            return true;
        }
    }
    return false;
}
}

bool uploadGuestBuffer(VkPhysicalDevice physicalDevice, VkDevice device,
                       const uint8_t* bytes, VkDeviceSize size,
                       VkBufferUsageFlags usage, GuestBuffer& output,
                       std::string& error) {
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
    uint32_t memoryType = 0;
    if (!findMemoryType(physicalDevice, requirements.memoryTypeBits,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            memoryType)) {
        error = "hostVisibleCoherentMemoryUnavailable";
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
    void* mapped = nullptr;
    result = vkMapMemory(device, candidate.memory, 0, size, 0, &mapped);
    if (result != VK_SUCCESS) {
        error = "vkMapMemory:" + std::to_string(result);
        destroyGuestBuffer(device, candidate);
        return false;
    }
    std::memcpy(mapped, bytes, static_cast<size_t>(size));
    vkUnmapMemory(device, candidate.memory);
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
