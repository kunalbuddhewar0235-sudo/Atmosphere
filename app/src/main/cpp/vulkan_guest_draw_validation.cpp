#include "vulkan_guest_draw_bridge.h"
#include <limits>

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

} // namespace peanuts::vulkan
