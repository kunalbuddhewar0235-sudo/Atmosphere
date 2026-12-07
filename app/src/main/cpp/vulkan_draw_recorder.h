#pragma once
#include "maxwell_vulkan_draw_description.h"
#include "vulkan_guest_buffer_cache.h"
#include <vulkan/vulkan.h>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::vulkan {
struct BoundVertexBuffer {
    uint8_t bufferId = 0;
    VkBuffer buffer = VK_NULL_HANDLE;
    VkDeviceSize offset = 0;
    VkDeviceSize size = 0;
    GuestBufferLease lease;
};

struct DrawRecordingResources {
    std::vector<BoundVertexBuffer> vertexBuffers;
    VkBuffer indexBuffer = VK_NULL_HANDLE;
    VkDeviceSize indexBufferOffset = 0;
    VkDeviceSize indexBufferSize = 0;
    GuestBufferLease indexBufferLease;
    bool indexUint8Supported = false;
};

struct DrawRecordingReport {
    bool recorded = false;
    bool indexed = false;
    uint32_t vertexBindingCount = 0;
    uint32_t first = 0;
    uint32_t count = 0;
    std::string error;
    // Keep this report alive until the fence for the recorded submission signals.
    std::vector<GuestBufferLease> retainedBufferLeases;
};

// Records a draw only when its Maxwell-derived description is already marked
// ready after guest-memory and vertex-fetch validation. Handles supplied here
// must refer to Vulkan buffers containing the validated/resolved allocations.
bool recordValidatedDraw(
    VkCommandBuffer commandBuffer,
    VkPipeline pipeline,
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    const DrawRecordingResources& resources,
    DrawRecordingReport& report);

// Call after queue submission; keep report alive until its fence completes.
void markDrawSubmissionUsed(GuestBufferCache& cache,
                            const DrawRecordingReport& report,
                            uint64_t submissionSerial);
}
