#include "vulkan_guest_draw_bridge.h"
#include <limits>
#include <utility>

namespace peanuts::vulkan {

bool acquireGuestDrawResources(
    peanuts::runtime::GuestDrawRuntime& guestRuntime,
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    GuestBufferCache& cache,
    bool indexUint8Supported,
    DrawRecordingResources& resources,
    std::vector<peanuts::gpu::GuestGpuBufferSnapshot>& snapshots,
    std::string& error) {
    error.clear();
    if (!guestRuntime.initialized() || !description.readyForVulkanPipeline ||
        !description.rangesValidated || description.bindings.empty()) {
        error = "guestDrawDescriptionNotReady";
        return false;
    }

    DrawRecordingResources candidateResources{};
    candidateResources.indexUint8Supported = indexUint8Supported;
    std::vector<peanuts::gpu::GuestGpuBufferSnapshot> candidateSnapshots;
    candidateSnapshots.reserve(description.bindings.size() +
                               (description.indexed ? 1u : 0u));

    for (const auto& binding : description.bindings) {
        if (binding.gpuAddress == 0 || binding.requiredBytes == 0 ||
            binding.requiredBytes > std::numeric_limits<size_t>::max()) {
            error = "invalidGuestVertexBindingRange";
            return false;
        }
        peanuts::gpu::GuestGpuBufferSnapshot snapshot{};
        if (!guestRuntime.snapshot(binding.gpuAddress,
                                   static_cast<size_t>(binding.requiredBytes),
                                   snapshot, error)) {
            error = "guestVertexSnapshot:" + error;
            return false;
        }
        GuestBufferLease lease;
        bool cacheHit = false;
        if (!cache.acquireLease(snapshot.cacheKey, snapshot.contentRevision,
                                snapshot.bytes.data(), snapshot.bytes.size(),
                                VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,
                                lease, cacheHit, error) || !lease) {
            error = "guestVertexLease:" + error;
            return false;
        }
        BoundVertexBuffer bound{};
        bound.bufferId = binding.bufferId;
        bound.size = lease->size;
        bound.lease = std::move(lease);
        candidateResources.vertexBuffers.push_back(std::move(bound));
        candidateSnapshots.push_back(std::move(snapshot));
    }

    if (description.indexed) {
        if (description.indexGpuAddress == 0 ||
            description.indexRequiredBytes == 0 ||
            description.indexRequiredBytes > std::numeric_limits<size_t>::max() ||
            (description.indexElementBytes != 1 &&
             description.indexElementBytes != 2 &&
             description.indexElementBytes != 4)) {
            error = "invalidGuestIndexBufferRange";
            return false;
        }
        peanuts::gpu::GuestGpuBufferSnapshot snapshot{};
        if (!guestRuntime.snapshot(description.indexGpuAddress,
                                   static_cast<size_t>(description.indexRequiredBytes),
                                   snapshot, error)) {
            error = "guestIndexSnapshot:" + error;
            return false;
        }
        GuestBufferLease lease;
        bool cacheHit = false;
        if (!cache.acquireLease(snapshot.cacheKey, snapshot.contentRevision,
                                snapshot.bytes.data(), snapshot.bytes.size(),
                                VK_BUFFER_USAGE_INDEX_BUFFER_BIT,
                                lease, cacheHit, error) || !lease) {
            error = "guestIndexLease:" + error;
            return false;
        }
        candidateResources.indexBufferSize = lease->size;
        candidateResources.indexBufferLease = std::move(lease);
        candidateSnapshots.push_back(std::move(snapshot));
    } else if (description.indexGpuAddress != 0 ||
               description.indexRequiredBytes != 0) {
        error = "unexpectedGuestIndexRangeForNonIndexedDraw";
        return false;
    }

    resources = std::move(candidateResources);
    snapshots = std::move(candidateSnapshots);
    return true;
}

} // namespace peanuts::vulkan
