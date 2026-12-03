#include "vulkan_draw_recorder.h"
#include <algorithm>
#include <limits>

namespace peanuts::vulkan {
namespace {
VkIndexType indexType(uint8_t bytes, bool uint8Supported) {
    switch (bytes) {
        case 1: return uint8Supported ? VK_INDEX_TYPE_UINT8_EXT : VK_INDEX_TYPE_MAX_ENUM;
        case 2: return VK_INDEX_TYPE_UINT16;
        case 4: return VK_INDEX_TYPE_UINT32;
        default: return VK_INDEX_TYPE_MAX_ENUM;
    }
}
uint32_t bindingNumber(bool bankB, uint8_t stream) {
    return static_cast<uint32_t>(stream) + (bankB ? 16u : 0u);
}
}

bool recordValidatedDraw(
    VkCommandBuffer commandBuffer,
    VkPipeline pipeline,
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    const DrawRecordingResources& resources,
    DrawRecordingReport& report) {
    report = {};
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

    for (const auto& expected : description.bindings) {
        const auto found = std::find_if(resources.vertexBuffers.begin(),
            resources.vertexBuffers.end(), [&](const BoundVertexBuffer& actual) {
                return actual.bankB == expected.bankB && actual.stream == expected.stream;
            });
        if (found == resources.vertexBuffers.end() || found->buffer == VK_NULL_HANDLE) {
            report.error = "missingResolvedVertexBuffer"; return false;
        }
        if (found->offset > found->size || expected.requiredBytes == 0 ||
            expected.requiredBytes > found->size - found->offset) {
            report.error = "vertexBufferDrawRangeOutOfBounds"; return false;
        }
    }
    for (size_t i = 0; i < resources.vertexBuffers.size(); ++i) {
        const auto& actual = resources.vertexBuffers[i];
        if (actual.buffer == VK_NULL_HANDLE) {
            report.error = "nullVertexBuffer"; return false;
        }
        for (size_t j = i + 1; j < resources.vertexBuffers.size(); ++j) {
            if (actual.bankB == resources.vertexBuffers[j].bankB &&
                actual.stream == resources.vertexBuffers[j].stream) {
                report.error = "duplicateVertexBufferBinding"; return false;
            }
        }
    }

    VkIndexType type = VK_INDEX_TYPE_MAX_ENUM;
    if (description.indexed) {
        type = indexType(description.indexElementBytes, resources.indexUint8Supported);
        if (type == VK_INDEX_TYPE_MAX_ENUM || resources.indexBuffer == VK_NULL_HANDLE) {
            report.error = "invalidIndexBufferOrElementSize"; return false;
        }
        if (resources.indexBufferOffset % description.indexElementBytes != 0) {
            report.error = "misalignedIndexBufferOffset"; return false;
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
    } else if (resources.indexBuffer != VK_NULL_HANDLE) {
        report.error = "unexpectedIndexBufferForNonIndexedDraw"; return false;
    }

    vkCmdBindPipeline(commandBuffer, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
    for (const auto& binding : description.bindings) {
        const auto found = std::find_if(resources.vertexBuffers.begin(),
            resources.vertexBuffers.end(), [&](const BoundVertexBuffer& actual) {
                return actual.bankB == binding.bankB && actual.stream == binding.stream;
            });
        const uint32_t index = bindingNumber(binding.bankB, binding.stream);
        const VkDeviceSize offset = found->offset;
        vkCmdBindVertexBuffers(commandBuffer, index, 1, &found->buffer, &offset);
        ++report.vertexBindingCount;
    }
    if (description.indexed) {
        vkCmdBindIndexBuffer(commandBuffer, resources.indexBuffer,
                             resources.indexBufferOffset, type);
        vkCmdDrawIndexed(commandBuffer, description.elementCount, 1,
                         description.firstVertexOrIndex, 0, 0);
    } else {
        vkCmdDraw(commandBuffer, description.elementCount, 1,
                  description.firstVertexOrIndex, 0);
    }
    report.recorded = true;
    return true;
}
}
