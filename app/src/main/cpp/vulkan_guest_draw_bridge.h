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

// Resolves every guest VA referenced by a validated draw and acquires
// immutable Vulkan buffer leases. Synthetic/legacy mode returns CPU snapshots;
// authenticated title mode uploads directly from Rust GuestMemory into the
// Rust-owned Vulkan cache and leaves the snapshot vector empty. The returned
// leases must remain alive through submission/fence completion. No Tegra
// hardware page-table behavior is inferred here.
bool acquireGuestDrawResources(
    peanuts::runtime::GuestDrawRuntime& guestRuntime,
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    GuestBufferCache& cache,
    bool indexUint8Supported,
    DrawRecordingResources& resources,
    std::vector<peanuts::gpu::GuestGpuBufferSnapshot>& snapshots,
    std::string& error);


struct AcquiredGuestDraw {
    uint8_t subchannel = 0;
    DrawRecordingResources resources{};
    std::vector<peanuts::gpu::GuestGpuBufferSnapshot> snapshots;
};

// Acquires the resources for an entire decoded command batch transactionally.
// The output is replaced only if every draw succeeds. On failure, leases held
// by already-staged draws are released as the temporary batch is discarded.
inline constexpr size_t kMaximumGuestDrawBatchSize = 1024;
bool acquireGuestDrawBatchResources(
    peanuts::runtime::GuestDrawRuntime& guestRuntime,
    const std::vector<peanuts::maxwell::GuestDrawCandidate>& draws,
    GuestBufferCache& cache,
    bool indexUint8Supported,
    std::vector<AcquiredGuestDraw>& output,
    std::string& error);

} // namespace peanuts::vulkan
