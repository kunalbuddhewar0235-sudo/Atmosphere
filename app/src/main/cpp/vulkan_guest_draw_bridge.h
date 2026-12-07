#pragma once
#include "guest_draw_runtime.h"
#include "vulkan_draw_recorder.h"
#include <string>
#include <vector>

namespace peanuts::vulkan {

// Validates the address and extent contract without touching Vulkan or guest memory.
bool validateGuestDrawResourceDescription(
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    std::string& error);

// Resolves every guest VA referenced by a validated draw, snapshots exactly the
// validated byte ranges, and acquires immutable Vulkan buffer leases. The
// returned resources and snapshots must remain alive through submission/fence
// completion. No Tegra page-table behavior is inferred here.
bool acquireGuestDrawResources(
    peanuts::runtime::GuestDrawRuntime& guestRuntime,
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    GuestBufferCache& cache,
    bool indexUint8Supported,
    DrawRecordingResources& resources,
    std::vector<peanuts::gpu::GuestGpuBufferSnapshot>& snapshots,
    std::string& error);

} // namespace peanuts::vulkan
