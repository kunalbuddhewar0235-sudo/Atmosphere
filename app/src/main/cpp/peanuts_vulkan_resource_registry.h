#pragma once
#include "peanuts_vulkan_resource_registry_ffi.h"
#include <cstdint>
#include <vector>

namespace peanuts::vulkan {

// Shared by every C++ lease so registry metadata outlives the manager whenever
// externally retained VulkanResourceObjects outlive the manager itself.
class VulkanResourceRegistry final {
public:
    VulkanResourceRegistry()
        : handle_(peanuts_vulkan_resource_registry_create()) {}
    ~VulkanResourceRegistry() {
        if (handle_) peanuts_vulkan_resource_registry_destroy(handle_);
    }
    VulkanResourceRegistry(const VulkanResourceRegistry&) = delete;
    VulkanResourceRegistry& operator=(const VulkanResourceRegistry&) = delete;

    bool valid() const { return handle_ != nullptr; }

    int32_t registerResource(uint32_t kind, const std::vector<uint64_t>& dependencies,
                             uint64_t& outputId) {
        outputId = 0;
        if (!handle_) return PEANUTS_RESOURCE_REGISTRY_INVALID_ARGUMENT;
        return peanuts_vulkan_resource_registry_register(
            handle_, kind, dependencies.data(), dependencies.size(), &outputId);
    }

    int32_t release(uint64_t resourceId) {
        if (!handle_) return PEANUTS_RESOURCE_REGISTRY_INVALID_ARGUMENT;
        return peanuts_vulkan_resource_registry_release(handle_, resourceId);
    }

    int32_t validate(uint64_t resourceId, uint32_t expectedKind = 0) const {
        if (!handle_) return PEANUTS_RESOURCE_REGISTRY_INVALID_ARGUMENT;
        return peanuts_vulkan_resource_registry_validate(handle_, resourceId, expectedKind);
    }

    int32_t pinMany(const std::vector<uint64_t>& resourceIds, uint32_t pinKind) {
        if (!handle_) return PEANUTS_RESOURCE_REGISTRY_INVALID_ARGUMENT;
        if (resourceIds.size() > PEANUTS_RESOURCE_PIN_MAX_BATCH)
            return PEANUTS_RESOURCE_REGISTRY_RESOURCE_LIMIT;
        return peanuts_vulkan_resource_registry_pin_many(
            handle_, resourceIds.data(), resourceIds.size(), pinKind);
    }

    int32_t unpinMany(const std::vector<uint64_t>& resourceIds, uint32_t pinKind) {
        if (!handle_) return PEANUTS_RESOURCE_REGISTRY_INVALID_ARGUMENT;
        if (resourceIds.size() > PEANUTS_RESOURCE_PIN_MAX_BATCH)
            return PEANUTS_RESOURCE_REGISTRY_RESOURCE_LIMIT;
        return peanuts_vulkan_resource_registry_unpin_many(
            handle_, resourceIds.data(), resourceIds.size(), pinKind);
    }

    bool stats(PeanutsVulkanResourceRegistryStats& output) const {
        if (!handle_) return false;
        return peanuts_vulkan_resource_registry_get_stats(handle_, &output) ==
               PEANUTS_RESOURCE_REGISTRY_OK;
    }

private:
    PeanutsVulkanResourceRegistryOpaque* handle_ = nullptr;
};

} // namespace peanuts::vulkan
