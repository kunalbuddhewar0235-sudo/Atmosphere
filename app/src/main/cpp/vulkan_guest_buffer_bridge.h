#pragma once
#include <vulkan/vulkan.h>
#include "peanuts_rust_core_ffi.h"
#include <cstdint>
#include <string>

namespace peanuts::vulkan {

// Owns one host-visible Vulkan buffer populated from an already range-validated
// guest allocation snapshot. The caller retains ownership of the guest memory.
struct GuestBuffer {
    VkBuffer buffer = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    VkDeviceSize size = 0; // Usable VkBuffer range requested by the guest draw.
    VkDeviceSize allocationSize = 0; // Actual VkDeviceMemory bytes required by Vulkan.
    // When true, buffer/memory ownership is held by the Rust GPU-memory
    // manager. memory is null because the Rust backend keeps it mapped.
    bool rustOwned = false;
    PeanutsRustGpuAllocation rustAllocation{};
    uint64_t titleSessionHandle = 0;
    uint64_t applicationPoolLeaseHandle = 0;
};

using GuestBufferAllocationPreflight = bool (*)(void* context,
                                                uint64_t allocationBytes,
                                                std::string& error);

bool uploadGuestBuffer(VkPhysicalDevice physicalDevice, VkDevice device,
                       const uint8_t* bytes, VkDeviceSize size,
                       VkBufferUsageFlags usage, GuestBuffer& output,
                       std::string& error);
bool uploadGuestBuffer(VkPhysicalDevice physicalDevice, VkDevice device,
                       const uint8_t* bytes, VkDeviceSize size,
                       VkBufferUsageFlags usage, GuestBuffer& output,
                       std::string& error,
                       GuestBufferAllocationPreflight preflight,
                       void* preflightContext);
void destroyGuestBuffer(VkDevice device, GuestBuffer& buffer);

} // namespace peanuts::vulkan
