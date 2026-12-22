#include "vulkan_draw_recorder.h"
#include <algorithm>
#include <limits>
#include <new>

namespace peanuts::vulkan {
namespace {
VkBuffer resolvedBuffer(const BoundVertexBuffer& binding) {
    return binding.lease ? binding.lease->buffer : binding.buffer;
}
VkBuffer resolvedIndexBuffer(const DrawRecordingResources& resources) {
    return resources.indexBufferLease ? resources.indexBufferLease->buffer : resources.indexBuffer;
}
VkIndexType indexType(uint8_t bytes, bool uint8Supported) {
    switch (bytes) {
        case 1: return uint8Supported ? VK_INDEX_TYPE_UINT8_EXT : VK_INDEX_TYPE_MAX_ENUM;
        case 2: return VK_INDEX_TYPE_UINT16;
        case 4: return VK_INDEX_TYPE_UINT32;
        default: return VK_INDEX_TYPE_MAX_ENUM;
    }
}
}

bool recordValidatedDraw(
    VkCommandBuffer commandBuffer,
    VkPipeline pipeline,
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    const DrawRecordingResources& resources,
    DrawRecordingReport& report) {
    report = {};
    report.retainedBufferLeases.clear();
    report.indexed = description.indexed;
    report.first = description.firstVertexOrIndex;
    report.count = description.elementCount;
    if (commandBuffer == VK_NULL_HANDLE || pipeline == VK_NULL_HANDLE) {
        report.error = "invalidCommandBufferOrPipeline"; return false;
    }
    if (!description.readyForVulkanPipeline || !description.rangesValidated ||
        !description.topologySupported || !description.vertexFormatsSupported ||
        !description.instanceRateSupported) {
        report.error = "drawDescriptionNotFullyValidated"; return false;
    }
    if (description.elementCount == 0) {
        report.error = "emptyDraw"; return false;
    }
    if (resources.vertexBuffers.size() != description.bindings.size()) {
        report.error = "vertexBufferBindingCountMismatch"; return false;
    }

    for (size_t i = 0; i < resources.vertexBuffers.size(); ++i) {
        for (size_t j = i + 1; j < resources.vertexBuffers.size(); ++j) {
            if (resources.vertexBuffers[i].bufferId == resources.vertexBuffers[j].bufferId) {
                report.error = "duplicateVertexBufferBinding"; return false;
            }
        }
    }

    for (const auto& expected : description.bindings) {
        const auto found = std::find_if(resources.vertexBuffers.begin(),
            resources.vertexBuffers.end(), [&](const BoundVertexBuffer& actual) {
                return actual.bufferId == expected.bufferId;
            });
        if (found == resources.vertexBuffers.end() || resolvedBuffer(*found) == VK_NULL_HANDLE) {
            report.error = "missingResolvedVertexBuffer"; return false;
        }
        if (found->offset > found->size || expected.requiredBytes == 0 ||
            expected.requiredBytes > found->size - found->offset ||
            (found->lease && (found->offset > found->lease->size ||
                              found->size > found->lease->size))) {
            report.error = "vertexBufferDrawRangeOutOfBounds"; return false;
        }
    }
    for (size_t i = 0; i < resources.vertexBuffers.size(); ++i) {
        const auto& actual = resources.vertexBuffers[i];
        if (resolvedBuffer(actual) == VK_NULL_HANDLE) {
            report.error = "nullVertexBuffer"; return false;
        }
    }

    VkIndexType type = VK_INDEX_TYPE_MAX_ENUM;
    if (description.indexed) {
        type = indexType(description.indexElementBytes, resources.indexUint8Supported);
        if (type == VK_INDEX_TYPE_MAX_ENUM || resolvedIndexBuffer(resources) == VK_NULL_HANDLE) {
            report.error = "invalidIndexBufferOrElementSize"; return false;
        }
        if (resources.indexBufferOffset % description.indexElementBytes != 0) {
            report.error = "misalignedIndexBufferOffset"; return false;
        }
        if (resources.indexBufferLease &&
            (resources.indexBufferOffset > resources.indexBufferLease->size ||
             resources.indexBufferSize > resources.indexBufferLease->size)) {
            report.error = "indexBufferLeaseExtentMismatch"; return false;
        }
        const uint64_t firstBytes =
            static_cast<uint64_t>(description.firstVertexOrIndex) * description.indexElementBytes;
        const uint64_t drawBytes =
            static_cast<uint64_t>(description.elementCount) * description.indexElementBytes;
        if (firstBytes > std::numeric_limits<uint64_t>::max() - drawBytes ||
            resources.indexBufferOffset > resources.indexBufferSize ||
            firstBytes + drawBytes > resources.indexBufferSize - resources.indexBufferOffset) {
            report.error = "indexBufferDrawRangeOutOfBounds"; return false;
        }
    } else if (resolvedIndexBuffer(resources) != VK_NULL_HANDLE) {
        report.error = "unexpectedIndexBufferForNonIndexedDraw"; return false;
    }

    // Retain every exact buffer revision before recording commands. A vector
    // growth failure after vkCmdBind* would leave commands referencing leases
    // that the report failed to retain, allowing premature Vulkan destruction.
    const size_t leaseCount = resources.vertexBuffers.size() +
        (description.indexed && resources.indexBufferLease ? 1u : 0u);
    try {
        report.retainedBufferLeases.reserve(leaseCount);
    } catch (const std::bad_alloc&) {
        report.error = "drawBufferLeaseRetentionAllocationFailed";
        return false;
    }

    vkCmdBindPipeline(commandBuffer, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
    for (const auto& binding : description.bindings) {
        const auto found = std::find_if(resources.vertexBuffers.begin(),
            resources.vertexBuffers.end(), [&](const BoundVertexBuffer& actual) {
                return actual.bufferId == binding.bufferId;
            });
        const uint32_t index = binding.bufferId;
        const VkDeviceSize offset = found->offset;
        const VkBuffer buffer = resolvedBuffer(*found);
        vkCmdBindVertexBuffers(commandBuffer, index, 1, &buffer, &offset);
        if (found->lease) report.retainedBufferLeases.push_back(found->lease);
        ++report.vertexBindingCount;
    }
    if (description.indexed) {
        const VkBuffer indexBuffer = resolvedIndexBuffer(resources);
        vkCmdBindIndexBuffer(commandBuffer, indexBuffer,
                             resources.indexBufferOffset, type);
        if (resources.indexBufferLease)
            report.retainedBufferLeases.push_back(resources.indexBufferLease);
        vkCmdDrawIndexed(commandBuffer, description.elementCount, 1,
                         description.firstVertexOrIndex, 0, 0);
    } else {
        vkCmdDraw(commandBuffer, description.elementCount, 1,
                  description.firstVertexOrIndex, 0);
    }
    report.recorded = true;
    return true;
}

void markDrawSubmissionUsed(GuestBufferCache& cache,
                            const DrawRecordingReport& report,
                            uint64_t submissionSerial) {
    std::string error;
    if (!cache.markSubmissionUsed(
            report.retainedBufferLeases, submissionSerial, error)) {
        // Preserve the legacy C++ lease serials if batched Rust metadata could
        // not be allocated. Leases still protect each native object through
        // the renderer's fence; Rust release remains conservative on failure.
        for (const auto& lease : report.retainedBufferLeases)
            cache.markUsed(lease, submissionSerial);
    }
}
}
