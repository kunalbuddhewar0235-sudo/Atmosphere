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
    if (!guestRuntime.initialized()) {
        error = "guestDrawRuntimeNotInitialized";
        return false;
    }
    if (!validateGuestDrawResourceDescription(description, error)) return false;

    DrawRecordingResources candidateResources{};
    candidateResources.indexUint8Supported = indexUint8Supported;
    std::vector<peanuts::gpu::GuestGpuBufferSnapshot> candidateSnapshots;
    candidateSnapshots.reserve(description.bindings.size() +
                               (description.indexed ? 1u : 0u));

    for (const auto& binding : description.bindings) {
        if (binding.requiredBytes == 0 ||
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
        if (!cache.acquireLease(snapshot.identity, snapshot.contentRevision,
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

        peanuts::gpu::GuestGpuBufferSnapshot snapshot{};
        if (!guestRuntime.snapshot(description.indexGpuAddress,
                                   static_cast<size_t>(description.indexRequiredBytes),
                                   snapshot, error)) {
            error = "guestIndexSnapshot:" + error;
            return false;
        }
        GuestBufferLease lease;
        bool cacheHit = false;
        if (!cache.acquireLease(snapshot.identity, snapshot.contentRevision,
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


bool acquireGuestDrawBatchResources(
    peanuts::runtime::GuestDrawRuntime& guestRuntime,
    const std::vector<peanuts::maxwell::GuestDrawCandidate>& draws,
    GuestBufferCache& cache,
    bool indexUint8Supported,
    std::vector<AcquiredGuestDraw>& output,
    std::string& error) {
    error.clear();
    if (!guestRuntime.initialized()) {
        error = "guestDrawRuntimeNotInitialized";
        return false;
    }
    if (draws.empty()) {
        error = "guestDrawBatchEmpty";
        return false;
    }
    if (draws.size() > kMaximumGuestDrawBatchSize) {
        error = "guestDrawBatchTooLarge";
        return false;
    }

    std::vector<AcquiredGuestDraw> candidate;
    candidate.reserve(draws.size());
    for (size_t index = 0; index < draws.size(); ++index) {
        AcquiredGuestDraw acquired{};
        acquired.subchannel = draws[index].subchannel;
        std::string drawError;
        if (!acquireGuestDrawResources(
                guestRuntime, draws[index].description, cache,
                indexUint8Supported, acquired.resources,
                acquired.snapshots, drawError)) {
            error = "draw[" + std::to_string(index) + "]: " + drawError;
            return false;
        }
        candidate.push_back(std::move(acquired));
    }

    output.swap(candidate);
    return true;
}

} // namespace peanuts::vulkan
