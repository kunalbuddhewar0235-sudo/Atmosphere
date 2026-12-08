#include "vulkan_device_resources.h"

namespace peanuts::vulkan {

VulkanDeviceResourceManager::VulkanDeviceResourceManager(
    VkPhysicalDevice physicalDevice, VkDevice device,
    uint64_t maxGuestBufferBytes)
    : physicalDevice_(physicalDevice),
      device_(device),
      guestBuffers_(physicalDevice, device, maxGuestBufferBytes),
      pipelineCache_(physicalDevice, device) {}

VulkanDeviceResourceManager::~VulkanDeviceResourceManager() {
    std::string ignored;
    (void)resetAfterDeviceIdle(ignored);
}

bool VulkanDeviceResourceManager::initialize(std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (initialized_) return true;
    if (physicalDevice_ == VK_NULL_HANDLE || device_ == VK_NULL_HANDLE) {
        error = "vulkanDeviceResourceManagerInvalidDevice";
        return false;
    }
    if (!pipelineCache_.initialize()) {
        error = "vulkanDeviceResourceManagerPipelineCacheInitializationFailed";
        return false;
    }
    lastSubmittedSerial_ = 0;
    completedSerial_ = 0;
    initialized_ = true;
    return true;
}

bool VulkanDeviceResourceManager::markSubmissionUsed(
    const DrawRecordingReport& report, uint64_t submissionSerial,
    std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (!initialized_) {
        error = "vulkanDeviceResourceManagerNotInitialized";
        return false;
    }
    if (submissionSerial == 0 || submissionSerial <= lastSubmittedSerial_) {
        error = "vulkanSubmissionSerialMustIncrease";
        return false;
    }
    markDrawSubmissionUsed(guestBuffers_, report, submissionSerial);
    lastSubmittedSerial_ = submissionSerial;
    return true;
}

bool VulkanDeviceResourceManager::collectCompletedSubmission(
    uint64_t completedSubmissionSerial, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (!initialized_) {
        error = "vulkanDeviceResourceManagerNotInitialized";
        return false;
    }
    if (completedSubmissionSerial < completedSerial_ ||
        completedSubmissionSerial > lastSubmittedSerial_) {
        error = "vulkanCompletedSubmissionSerialOutOfRange";
        return false;
    }
    completedSerial_ = completedSubmissionSerial;
    guestBuffers_.collect(completedSerial_);
    return true;
}

bool VulkanDeviceResourceManager::resetAfterDeviceIdle(std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (device_ == VK_NULL_HANDLE) {
        error = "vulkanDeviceResourceManagerInvalidDevice";
        return false;
    }
    const VkResult idle = vkDeviceWaitIdle(device_);
    if (idle != VK_SUCCESS) {
        error = "vulkanDeviceWaitIdle:" + std::to_string(idle);
        return false;
    }
    if (!guestBuffers_.reset()) {
        error = "vulkanGuestBufferLeasesStillOwned";
        return false;
    }
    pipelineCache_.reset();
    lastSubmittedSerial_ = 0;
    completedSerial_ = 0;
    initialized_ = false;
    return true;
}

uint64_t VulkanDeviceResourceManager::lastSubmittedSerial() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return lastSubmittedSerial_;
}

uint64_t VulkanDeviceResourceManager::completedSerial() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return completedSerial_;
}

bool VulkanDeviceResourceManager::initialized() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return initialized_;
}

} // namespace peanuts::vulkan
