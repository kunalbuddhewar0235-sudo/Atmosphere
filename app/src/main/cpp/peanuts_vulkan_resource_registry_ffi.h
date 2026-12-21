#pragma once
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct PeanutsVulkanResourceRegistryOpaque PeanutsVulkanResourceRegistryOpaque;

typedef struct PeanutsVulkanResourceRegistryStats {
    uint64_t active_resources;
    uint64_t allocated_slots;
    uint64_t reusable_slots;
} PeanutsVulkanResourceRegistryStats;

enum {
    PEANUTS_RESOURCE_REGISTRY_OK = 0,
    PEANUTS_RESOURCE_REGISTRY_INVALID_ARGUMENT = -1,
    PEANUTS_RESOURCE_REGISTRY_STALE_ID = -2,
    PEANUTS_RESOURCE_REGISTRY_DUPLICATE_DEPENDENCY = -3,
    PEANUTS_RESOURCE_REGISTRY_TOO_MANY_DEPENDENCIES = -4,
    PEANUTS_RESOURCE_REGISTRY_DEPENDENCY_IN_USE = -5,
    PEANUTS_RESOURCE_REGISTRY_RESOURCE_LIMIT = -6,
    PEANUTS_RESOURCE_REGISTRY_DEPENDENCY_COUNT_OVERFLOW = -7,
    PEANUTS_RESOURCE_REGISTRY_KIND_MISMATCH = -8,
    PEANUTS_RESOURCE_REGISTRY_RESOURCE_PINNED = -9,
    PEANUTS_RESOURCE_REGISTRY_PIN_COUNT_OVERFLOW = -10,
    PEANUTS_RESOURCE_REGISTRY_PIN_NOT_HELD = -11,
    PEANUTS_RESOURCE_REGISTRY_DUPLICATE_RESOURCE = -12
};

enum {
    PEANUTS_RESOURCE_PIN_GPU_MAPPING = 1,
    PEANUTS_RESOURCE_PIN_IN_FLIGHT = 2,
    PEANUTS_RESOURCE_PIN_MAX_BATCH = 4096
};

PeanutsVulkanResourceRegistryOpaque* peanuts_vulkan_resource_registry_create(void);
void peanuts_vulkan_resource_registry_destroy(PeanutsVulkanResourceRegistryOpaque* registry);
int32_t peanuts_vulkan_resource_registry_register(
    PeanutsVulkanResourceRegistryOpaque* registry, uint32_t kind,
    const uint64_t* dependencies, size_t dependency_count, uint64_t* out_resource_id);
int32_t peanuts_vulkan_resource_registry_release(
    PeanutsVulkanResourceRegistryOpaque* registry, uint64_t resource_id);
int32_t peanuts_vulkan_resource_registry_validate(
    PeanutsVulkanResourceRegistryOpaque* registry, uint64_t resource_id,
    uint32_t expected_kind);
int32_t peanuts_vulkan_resource_registry_pin_many(
    PeanutsVulkanResourceRegistryOpaque* registry, const uint64_t* resource_ids,
    size_t resource_count, uint32_t pin_kind);
int32_t peanuts_vulkan_resource_registry_unpin_many(
    PeanutsVulkanResourceRegistryOpaque* registry, const uint64_t* resource_ids,
    size_t resource_count, uint32_t pin_kind);
int32_t peanuts_vulkan_resource_registry_get_stats(
    PeanutsVulkanResourceRegistryOpaque* registry,
    PeanutsVulkanResourceRegistryStats* output);

#ifdef __cplusplus
}
#endif
