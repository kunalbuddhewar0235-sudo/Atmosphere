#pragma once
#include <vulkan/vulkan.h>
#include <cstdint>
#include <string>

namespace peanuts::vulkan {

// Owns one host-visible Vulkan buffer populated from an already range-validated
// guest allocation snapshot. The caller retains ownership of the guest memory.
struct GuestBuffer {
    VkBuffer buffer = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    VkDeviceSize size = 0;
};

bool uploadGuestBuffer(VkPhysicalDevice physicalDevice, VkDevice device,
                       const uint8_t* bytes, VkDeviceSize size,
                       VkBufferUsageFlags usage, GuestBuffer& output,
                       std::string& error);
void destroyGuestBuffer(VkDevice device, GuestBuffer& buffer);

} // namespace peanuts::vulkan
