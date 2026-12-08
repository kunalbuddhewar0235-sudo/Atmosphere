#pragma once

#include "vulkan_draw_recorder.h"
#include "vulkan_guest_buffer_cache.h"
#include "vulkan_pipeline_cache.h"

#include <cstdint>
#include <mutex>
#include <string>

namespace peanuts::vulkan {

// Device-scoped owner for reusable guest buffers and graphics-pipeline cache.
// VkDevice and VkPhysicalDevice are borrowed: the caller must keep the device
// alive longer than this manager. Submission serials are supplied only after
// vkQueueSubmit succeeds; completion serials are supplied only after the
// corresponding fence or equivalent completion primitive has signalled.
class VulkanDeviceResourceManager {
public:
    VulkanDeviceResourceManager(
        VkPhysicalDevice physicalDevice,
        VkDevice device,
        uint64_t maxGuestBufferBytes = 64ULL * 1024ULL * 1024ULL);
    ~VulkanDeviceResourceManager();

    VulkanDeviceResourceManager(const VulkanDeviceResourceManager&) = delete;
    VulkanDeviceResourceManager& operator=(const VulkanDeviceResourceManager&) = delete;

    bool initialize(std::string& error);

    GuestBufferCache& guestBuffers() { return guestBuffers_; }
    PipelineCache& pipelines() { return pipelineCache_; }

    bool markSubmissionUsed(const DrawRecordingReport& report,
                            uint64_t submissionSerial,
                            std::string& error);
    bool collectCompletedSubmission(uint64_t completedSubmissionSerial,
                                    std::string& error);

    // Waits for the borrowed device to become idle, then releases cached
    // resources. Fails rather than clearing cache accounting while leases are
    // still externally owned.
    bool resetAfterDeviceIdle(std::string& error);

    uint64_t lastSubmittedSerial() const;
    uint64_t completedSerial() const;
    bool initialized() const;

private:
    VkPhysicalDevice physicalDevice_ = VK_NULL_HANDLE;
    VkDevice device_ = VK_NULL_HANDLE;
    GuestBufferCache guestBuffers_;
    PipelineCache pipelineCache_;
    mutable std::mutex mutex_;
    uint64_t lastSubmittedSerial_ = 0;
    uint64_t completedSerial_ = 0;
    bool initialized_ = false;
};

} // namespace peanuts::vulkan
