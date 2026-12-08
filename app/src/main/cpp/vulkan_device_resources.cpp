#include "vulkan_device_resources.h"
#include <algorithm>
#include <new>
#include <limits>
#include <utility>

namespace peanuts::vulkan {

VulkanDeviceResourceManager::VulkanDeviceResourceManager(
    VkPhysicalDevice physicalDevice, VkDevice device,
    uint64_t maxGuestBufferBytes)
    : physicalDevice_(physicalDevice),
      device_(device),
      guestBuffers_(physicalDevice, device, maxGuestBufferBytes),
      pipelineCache_(physicalDevice, device),
      resourceLifetime_(std::make_shared<VulkanResourceDeviceLifetime>(device)) {}

VulkanDeviceResourceManager::~VulkanDeviceResourceManager() {
    std::string ignored;
    (void)resetAfterDeviceIdle(ignored);
    if (resourceLifetime_) {
        std::lock_guard<std::mutex> lock(resourceLifetime_->mutex);
        resourceLifetime_->alive = false;
        resourceLifetime_->device = VK_NULL_HANDLE;
    }
}

VulkanResourceObject::VulkanResourceObject(
    std::shared_ptr<VulkanResourceDeviceLifetime> lifetime,
    VulkanResourceKind kind, VulkanResourceHandles handles,
    std::vector<VulkanResourceLease> dependencies)
    : lifetime_(std::move(lifetime)), kind_(kind), handles_(handles),
      dependencies_(std::move(dependencies)) {}

VulkanResourceObject::~VulkanResourceObject() {
    if (!lifetime_) return;
    std::lock_guard<std::mutex> lock(lifetime_->mutex);
    if (!lifetime_->alive || lifetime_->device == VK_NULL_HANDLE) return;
    const VkDevice device = lifetime_->device;
    switch (kind_) {
        case VulkanResourceKind::BufferAllocation:
            if (handles_.buffer) vkDestroyBuffer(device, handles_.buffer, nullptr);
            if (handles_.memory) vkFreeMemory(device, handles_.memory, nullptr);
            break;
        case VulkanResourceKind::ImageAllocation:
            if (handles_.image) vkDestroyImage(device, handles_.image, nullptr);
            if (handles_.memory) vkFreeMemory(device, handles_.memory, nullptr);
            break;
        case VulkanResourceKind::ImageView:
            if (handles_.imageView) vkDestroyImageView(device, handles_.imageView, nullptr);
            break;
        case VulkanResourceKind::Sampler:
            if (handles_.sampler) vkDestroySampler(device, handles_.sampler, nullptr);
            break;
        case VulkanResourceKind::RenderPass:
            if (handles_.renderPass) vkDestroyRenderPass(device, handles_.renderPass, nullptr);
            break;
        case VulkanResourceKind::Framebuffer:
            if (handles_.framebuffer) vkDestroyFramebuffer(device, handles_.framebuffer, nullptr);
            break;
        case VulkanResourceKind::DescriptorBundle:
            if (handles_.descriptorPool) vkDestroyDescriptorPool(device, handles_.descriptorPool, nullptr);
            if (handles_.descriptorSetLayout)
                vkDestroyDescriptorSetLayout(device, handles_.descriptorSetLayout, nullptr);
            break;
    }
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

bool VulkanDeviceResourceManager::adoptResource(
    VulkanResourceKind kind, const VulkanResourceHandles& handles,
    const std::vector<VulkanResourceLease>& dependencies,
    VulkanResourceLease& output, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    output.reset();
    if (!initialized_ || !resourceLifetime_) {
        error = "vulkanDeviceResourceManagerNotInitialized";
        return false;
    }
    for (const auto& dependency : dependencies) {
        if (!dependency || dependency->lifetime_.get() != resourceLifetime_.get()) {
            error = "vulkanResourceDependencyDeviceMismatch";
            return false;
        }
    }
    {
        std::lock_guard<std::mutex> lifetimeLock(resourceLifetime_->mutex);
        if (!resourceLifetime_->alive || resourceLifetime_->device != device_) {
            error = "vulkanResourceDeviceLifetimeExpired";
            return false;
        }
    }
    try {
        output = VulkanResourceLease(new VulkanResourceObject(
            resourceLifetime_, kind, handles, dependencies));
    } catch (const std::bad_alloc&) {
        error = "vulkanResourceLeaseAllocationFailed";
        return false;
    }
    return true;
}

bool VulkanDeviceResourceManager::adoptBufferAllocation(
    VkBuffer buffer, VkDeviceMemory memory, VulkanResourceLease& output,
    std::string& error) {
    if (!buffer || !memory) { error = "vulkanBufferAllocationHandlesInvalid"; output.reset(); return false; }
    VulkanResourceHandles h{}; h.buffer = buffer; h.memory = memory;
    return adoptResource(VulkanResourceKind::BufferAllocation, h, {}, output, error);
}

bool VulkanDeviceResourceManager::adoptImageAllocation(
    VkImage image, VkDeviceMemory memory, VulkanResourceLease& output,
    std::string& error) {
    if (!image || !memory) { error = "vulkanImageAllocationHandlesInvalid"; output.reset(); return false; }
    VulkanResourceHandles h{}; h.image = image; h.memory = memory;
    return adoptResource(VulkanResourceKind::ImageAllocation, h, {}, output, error);
}

bool VulkanDeviceResourceManager::adoptImageView(
    VkImageView view, const std::vector<VulkanResourceLease>& dependencies,
    VulkanResourceLease& output, std::string& error) {
    if (!view) { error = "vulkanImageViewHandleInvalid"; output.reset(); return false; }
    VulkanResourceHandles h{}; h.imageView = view;
    return adoptResource(VulkanResourceKind::ImageView, h, dependencies, output, error);
}

bool VulkanDeviceResourceManager::adoptSampler(
    VkSampler sampler, VulkanResourceLease& output, std::string& error) {
    if (!sampler) { error = "vulkanSamplerHandleInvalid"; output.reset(); return false; }
    VulkanResourceHandles h{}; h.sampler = sampler;
    return adoptResource(VulkanResourceKind::Sampler, h, {}, output, error);
}

bool VulkanDeviceResourceManager::adoptRenderPass(
    VkRenderPass renderPass, VulkanResourceLease& output, std::string& error) {
    if (!renderPass) { error = "vulkanRenderPassHandleInvalid"; output.reset(); return false; }
    VulkanResourceHandles h{}; h.renderPass = renderPass;
    return adoptResource(VulkanResourceKind::RenderPass, h, {}, output, error);
}

bool VulkanDeviceResourceManager::adoptFramebuffer(
    VkFramebuffer framebuffer, const std::vector<VulkanResourceLease>& dependencies,
    VulkanResourceLease& output, std::string& error) {
    if (!framebuffer || dependencies.empty()) {
        error = "vulkanFramebufferHandlesOrDependenciesInvalid"; output.reset(); return false;
    }
    VulkanResourceHandles h{}; h.framebuffer = framebuffer;
    return adoptResource(VulkanResourceKind::Framebuffer, h, dependencies, output, error);
}

bool VulkanDeviceResourceManager::adoptDescriptorBundle(
    VkDescriptorPool pool, VkDescriptorSetLayout layout, VkDescriptorSet set,
    const std::vector<VulkanResourceLease>& dependencies,
    VulkanResourceLease& output, std::string& error) {
    if (!pool || !layout || !set) {
        error = "vulkanDescriptorBundleHandlesInvalid"; output.reset(); return false;
    }
    VulkanResourceHandles h{}; h.descriptorPool = pool; h.descriptorSetLayout = layout;
    h.descriptorSet = set;
    return adoptResource(VulkanResourceKind::DescriptorBundle, h, dependencies, output, error);
}

bool VulkanDeviceResourceManager::markResourceSubmissionUsed(
    uint64_t submissionSerial, const std::vector<VulkanResourceLease>& resources,
    std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (!initialized_) {
        error = "vulkanDeviceResourceManagerNotInitialized";
        return false;
    }
    if (submissionSerial == 0 || submissionSerial <= completedSerial_ ||
        completedOutOfOrder_.find(submissionSerial) != completedOutOfOrder_.end()) {
        error = "vulkanResourceSubmissionSerialOutOfRange";
        return false;
    }
    bool newlyRegistered = false;
    try {
        const auto registration = outstandingSubmissions_.insert(submissionSerial);
        newlyRegistered = registration.second;
        std::vector<VulkanResourceLease> retained;
        const auto existing = inFlightResources_.find(submissionSerial);
        if (existing != inFlightResources_.end()) retained = existing->second;
        retained.reserve(retained.size() + resources.size());
        for (const auto& resource : resources) {
            if (!resource || resource->lifetime_.get() != resourceLifetime_.get()) {
                if (newlyRegistered) outstandingSubmissions_.erase(submissionSerial);
                error = "vulkanSubmissionResourceDeviceMismatch";
                return false;
            }
            if (std::find(retained.begin(), retained.end(), resource) == retained.end())
                retained.push_back(resource);
        }
        if (!retained.empty())
            inFlightResources_.insert_or_assign(submissionSerial, std::move(retained));
    } catch (const std::bad_alloc&) {
        if (newlyRegistered) outstandingSubmissions_.erase(submissionSerial);
        error = "vulkanSubmissionResourceRetentionAllocationFailed";
        return false;
    }
    if (submissionSerial > lastSubmittedSerial_) lastSubmittedSerial_ = submissionSerial;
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
    try {
        outstandingSubmissions_.insert(submissionSerial);
    } catch (const std::bad_alloc&) {
        error = "vulkanSubmissionRegistrationAllocationFailed";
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
    if (completedSubmissionSerial == completedSerial_ ||
        completedOutOfOrder_.find(completedSubmissionSerial) != completedOutOfOrder_.end())
        return true;
    const auto outstanding = outstandingSubmissions_.find(completedSubmissionSerial);
    if (outstanding == outstandingSubmissions_.end()) {
        error = "vulkanCompletionForUnsubmittedSerial";
        return false;
    }

    // A fence proves completion only for its own submission. Retire exactly
    // that serial; a later completion must not imply an earlier one completed.
    try {
        completedOutOfOrder_.insert(completedSubmissionSerial);
    } catch (const std::bad_alloc&) {
        error = "vulkanCompletionTrackingAllocationFailed";
        return false;
    }
    outstandingSubmissions_.erase(outstanding);
    inFlightResources_.erase(completedSubmissionSerial);

    // Guest-buffer collection receives only the contiguous completion watermark.
    while (completedSerial_ != std::numeric_limits<uint64_t>::max()) {
        const uint64_t nextSerial = completedSerial_ + 1;
        const auto next = completedOutOfOrder_.find(nextSerial);
        if (next == completedOutOfOrder_.end()) break;
        completedOutOfOrder_.erase(next);
        completedSerial_ = nextSerial;
    }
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
    // Device idle proves every queue submission complete, including any gaps.
    inFlightResources_.clear();
    outstandingSubmissions_.clear();
    completedOutOfOrder_.clear();
    completedSerial_ = lastSubmittedSerial_;
    guestBuffers_.collect(completedSerial_);
    if (resourceLifetime_ && resourceLifetime_.use_count() != 1) {
        error = "vulkanOwnedResourceLeasesStillOwned";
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
