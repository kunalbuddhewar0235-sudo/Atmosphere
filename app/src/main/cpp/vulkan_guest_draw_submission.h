#pragma once

#include "vulkan_guest_draw_bridge.h"
#include <cstddef>
#include <cstdint>
#include <functional>
#include <string>
#include <vector>

namespace peanuts::vulkan {

// The renderer owns pipeline creation and must return a pipeline compatible
// with the supplied validated draw description. Shader translation and
// Maxwell render-state interpretation deliberately remain outside this layer.
using GuestDrawPipelineResolver = std::function<bool(
    const peanuts::maxwell::VulkanPipelineStateDescription&,
    VkPipeline&, std::string&)>;

struct GuestPushbufferSubmissionReport {
    peanuts::maxwell::GuestCommandProcessReport command{};
    // Each report retains the exact immutable guest-buffer revisions referenced
    // by its recorded commands. Keep this report alive until the GPU fence.
    std::vector<DrawRecordingReport> draws;
    size_t recordedDraws = 0;
    bool complete = false;
    // Metadata for the versioned C++ -> Rust batch validated before any
    // resource acquisition or Vulkan command recording.
    bool graphicsBatchValidated = false;
    uint32_t graphicsBatchPacketCount = 0;
    uint32_t graphicsBatchBytes = 0;
    uint64_t graphicsBatchSequence = 0;
    // Vulkan command recording cannot be rolled back. If a later draw fails,
    // discard/reset the command buffer before attempting to submit it.
    bool commandBufferMayContainPartialCommands = false;
    std::string error;
};

// Runs the connected guest-command -> validated draw -> resource lease ->
// Vulkan command-recording path. The command buffer must already be recording
// inside the render-pass/dynamic-rendering scope expected by the resolved
// pipelines. This function does not submit the queue or create pipelines.
bool recordGuestPushbufferDraws(
    peanuts::runtime::GuestDrawRuntime& guestRuntime,
    uint64_t guestGpuVa, size_t wordCount,
    GuestBufferCache& cache,
    VkCommandBuffer commandBuffer,
    const GuestDrawPipelineResolver& resolvePipeline,
    bool indexUint8Supported,
    GuestPushbufferSubmissionReport& output,
    std::string& error);

// Convenience engine entry point for the authenticated Rust title process.
// Guest pushbuffer, vertex and index reads all come from the same title-owned
// GuestMemory/GPU-VA map; no synthetic C++ GuestDrawRuntime is created. The
// caller retains output until its real renderer fence completes. This function
// records into, but never submits, the caller's command buffer.
bool recordAuthenticatedTitlePushbufferDraws(
    uint64_t titleSessionHandle,
    uint64_t pushbufferGpuVa, size_t wordCount,
    GuestBufferCache& cache,
    VkCommandBuffer commandBuffer,
    const GuestDrawPipelineResolver& resolvePipeline,
    bool indexUint8Supported,
    GuestPushbufferSubmissionReport& output,
    std::string& error);

// Call after queue submission; retain the submission report until its fence
// completes, then release it and collect retired cache entries.
void markGuestPushbufferSubmissionUsed(
    GuestBufferCache& cache,
    const GuestPushbufferSubmissionReport& report,
    uint64_t submissionSerial);

} // namespace peanuts::vulkan
