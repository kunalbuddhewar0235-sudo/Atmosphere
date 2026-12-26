#include "vulkan_guest_draw_bridge.h"
#include <limits>
#include <new>
#include <stdexcept>
#include <utility>

namespace peanuts::vulkan {
namespace {

void setAllocationFailureError(std::string& error, const char* message) noexcept {
    error.clear();
    try {
            error.assign(message);
        } catch (...) {
            // Error reporting itself must not let an out-of-memory exception escape.
            error.clear();
        }
    }

    } // namespace

    bool acquireGuestDrawResources(
        peanuts::runtime::GuestDrawRuntime& guestRuntime,
        const peanuts::maxwell::VulkanPipelineStateDescription& description,
        GuestBufferCache& cache,
        bool indexUint8Supported,
        DrawRecordingResources& resources,
        std::vector<peanuts::gpu::GuestGpuBufferSnapshot>& snapshots,
        std::string& error) {
        error.clear();
        try {
        if (!guestRuntime.initialized()) {
            error = "guestDrawRuntimeNotInitialized";
            return false;
        }
        if (!validateGuestDrawResourceDescription(description, error)) return false;

        const uint64_t titleSessionHandle =
            guestRuntime.authenticatedTitleSessionHandle();
        DrawRecordingResources candidateResources{};
        candidateResources.indexUint8Supported = indexUint8Supported;
        std::vector<peanuts::gpu::GuestGpuBufferSnapshot> candidateSnapshots;
        if (description.indexed &&
            description.bindings.size() == std::numeric_limits<size_t>::max()) {
            error = "guestDrawResourceCountOverflow";
            return false;
        }
        candidateSnapshots.reserve(description.bindings.size() +
                                   (description.indexed ? 1u : 0u));
        // Reserve all cache-lease metadata before acquiring the first GPU owner.
        // The pushes below are then allocation-free and a failure leaves no
        // partially published output vectors.
        candidateResources.vertexBuffers.reserve(description.bindings.size());

        for (const auto& binding : description.bindings) {
            if (binding.requiredBytes == 0 ||
                binding.requiredBytes > std::numeric_limits<size_t>::max()) {
                error = "invalidGuestVertexBindingRange";
                return false;
            }
            GuestBufferLease lease;
            bool cacheHit = false;
            if (titleSessionHandle != 0) {
                if (!cache.acquireTitleGpuVaLease(
                        titleSessionHandle, binding.gpuAddress,
                        static_cast<VkDeviceSize>(binding.requiredBytes),
                        VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,
                        lease, cacheHit, error) || !lease) {
                    error = "guestVertexTitleGpuVaLease:" + error;
                    return false;
                }
            } else {
                peanuts::gpu::GuestGpuBufferSnapshot snapshot{};
                if (!guestRuntime.snapshot(binding.gpuAddress,
                                           static_cast<size_t>(binding.requiredBytes),
                                           snapshot, error)) {
                    error = "guestVertexSnapshot:" + error;
                    return false;
                }
                if (!cache.acquireLease(snapshot.identity, snapshot.contentRevision,
                                        snapshot.bytes.data(), snapshot.bytes.size(),
                                        VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,
                                        lease, cacheHit, error) || !lease) {
                    error = "guestVertexLease:" + error;
                    return false;
                }
                candidateSnapshots.push_back(std::move(snapshot));
            }
            BoundVertexBuffer bound{};
            bound.bufferId = binding.bufferId;
            bound.size = lease->size;
            bound.lease = std::move(lease);
            candidateResources.vertexBuffers.push_back(std::move(bound));
        }

        if (description.indexed) {

            GuestBufferLease lease;
            bool cacheHit = false;
            if (titleSessionHandle != 0) {
                if (!cache.acquireTitleGpuVaLease(
                        titleSessionHandle, description.indexGpuAddress,
                        static_cast<VkDeviceSize>(description.indexRequiredBytes),
                        VK_BUFFER_USAGE_INDEX_BUFFER_BIT,
                        lease, cacheHit, error) || !lease) {
                    error = "guestIndexTitleGpuVaLease:" + error;
                    return false;
                }
            } else {
                peanuts::gpu::GuestGpuBufferSnapshot snapshot{};
                if (!guestRuntime.snapshot(description.indexGpuAddress,
                                           static_cast<size_t>(description.indexRequiredBytes),
                                           snapshot, error)) {
                    error = "guestIndexSnapshot:" + error;
                    return false;
                }
                if (!cache.acquireLease(snapshot.identity, snapshot.contentRevision,
                                        snapshot.bytes.data(), snapshot.bytes.size(),
                                        VK_BUFFER_USAGE_INDEX_BUFFER_BIT,
                                        lease, cacheHit, error) || !lease) {
                    error = "guestIndexLease:" + error;
                    return false;
                }
                candidateSnapshots.push_back(std::move(snapshot));
            }
            candidateResources.indexBufferSize = lease->size;
            candidateResources.indexBufferLease = std::move(lease);
        } else if (description.indexGpuAddress != 0 ||
                   description.indexRequiredBytes != 0) {
            error = "unexpectedGuestIndexRangeForNonIndexedDraw";
            return false;
        }

        resources = std::move(candidateResources);
        snapshots = std::move(candidateSnapshots);
        return true;
    } catch (const std::bad_alloc&) {
        setAllocationFailureError(error, "guestDrawResourceMetadataAllocationFailed");
        return false;
    } catch (const std::length_error&) {
        setAllocationFailureError(error, "guestDrawResourceMetadataCapacityExceeded");
        return false;
    }
}


bool acquireGuestDrawBatchResources(
    peanuts::runtime::GuestDrawRuntime& guestRuntime,
    const std::vector<peanuts::maxwell::GuestDrawCandidate>& draws,
    GuestBufferCache& cache,
    bool indexUint8Supported,
    std::vector<AcquiredGuestDraw>& output,
    std::string& error) {
    error.clear();
    try {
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
        // Batch output capacity is secured before any draw resources are acquired.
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
    } catch (const std::bad_alloc&) {
        setAllocationFailureError(error, "guestDrawBatchMetadataAllocationFailed");
        return false;
    } catch (const std::length_error&) {
        setAllocationFailureError(error, "guestDrawBatchMetadataCapacityExceeded");
        return false;
    }
}

} // namespace peanuts::vulkan
