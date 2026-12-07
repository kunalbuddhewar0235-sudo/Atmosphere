#include "vulkan_guest_draw_bridge.h"
#include <limits>
#include <utility>

namespace peanuts::vulkan {

bool validateGuestDrawResourceDescription(
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    std::string& error) {
    error.clear();
    if (!description.readyForVulkanPipeline || !description.rangesValidated ||
        description.bindings.empty() || description.bindings.size() > 16 ||
        description.elementCount == 0) {
        error = "guestDrawDescriptionNotReady";
        return false;
    }
    for (size_t i = 0; i < description.bindings.size(); ++i) {
        const auto& binding = description.bindings[i];
        if (binding.requiredBytes == 0 ||
            binding.requiredBytes > std::numeric_limits<size_t>::max() ||
            binding.gpuAddress > std::numeric_limits<uint64_t>::max() - binding.requiredBytes) {
            error = "invalidGuestVertexBindingRange";
            return false;
        }
        if (binding.bufferId >= 16) {
            error = "guestVertexBindingIdOutOfRange";
            return false;
        }
        for (size_t j = i + 1; j < description.bindings.size(); ++j) {
            if (binding.bufferId == description.bindings[j].bufferId) {
                error = "duplicateGuestVertexBindingId";
                return false;
            }
        }
    }

    if (!description.indexed) {
        if (description.indexGpuAddress != 0 || description.indexRequiredBytes != 0 ||
            description.indexElementBytes != 0) {
            error = "unexpectedGuestIndexRangeForNonIndexedDraw";
            return false;
        }
        if (static_cast<uint64_t>(description.firstVertexOrIndex) +
                description.elementCount > std::numeric_limits<uint32_t>::max() + uint64_t{1}) {
            error = "nonIndexedDrawRangeOverflow";
            return false;
        }
        return true;
    }

    if (description.indexElementBytes != 1 && description.indexElementBytes != 2 &&
        description.indexElementBytes != 4) {
        error = "invalidGuestIndexElementSize";
        return false;
    }
    const uint64_t indexEnd = static_cast<uint64_t>(description.firstVertexOrIndex) +
                              description.elementCount;
    if (indexEnd > std::numeric_limits<uint64_t>::max() /
                       description.indexElementBytes) {
        error = "guestIndexDrawRangeOverflow";
        return false;
    }
    const uint64_t requiredEnd = indexEnd * description.indexElementBytes;
    if (description.indexRequiredBytes < requiredEnd ||
        description.indexRequiredBytes > std::numeric_limits<size_t>::max() ||
        description.indexGpuAddress % description.indexElementBytes != 0 ||
        description.indexGpuAddress >
            std::numeric_limits<uint64_t>::max() - description.indexRequiredBytes) {
        error = "invalidGuestIndexBufferRange";
        return false;
    }
    return true;
}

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
