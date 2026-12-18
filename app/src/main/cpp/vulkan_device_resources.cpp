#include "vulkan_device_resources.h"
#include <algorithm>
#include <new>
#include <limits>
#include <utility>
#include <set>

namespace peanuts::vulkan {
namespace {
std::mutex g_resourceManagerRegistryMutex;
std::set<VulkanDeviceResourceManager*> g_resourceManagerRegistry;
}

VulkanDeviceResourceManager::VulkanDeviceResourceManager(
    VkPhysicalDevice physicalDevice, VkDevice device,
    uint64_t maxGuestBufferBytes)
    : physicalDevice_(physicalDevice),
      device_(device),
      resourceLifetime_(std::make_shared<VulkanResourceDeviceLifetime>(
          device, std::make_shared<VramMemoryManager>(maxGuestBufferBytes))),
      guestBuffers_(physicalDevice, device, maxGuestBufferBytes,
                    resourceLifetime_->memoryManager),
      pipelineCache_(physicalDevice, device) {
    std::lock_guard<std::mutex> registryLock(g_resourceManagerRegistryMutex);
    g_resourceManagerRegistry.insert(this);
}

VulkanDeviceResourceManager::~VulkanDeviceResourceManager() {
    {
        std::lock_guard<std::mutex> registryLock(g_resourceManagerRegistryMutex);
        g_resourceManagerRegistry.erase(this);
    }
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
    std::vector<VulkanResourceLease> dependencies, uint64_t memoryAllocationId)
    : lifetime_(std::move(lifetime)), kind_(kind), handles_(handles),
      dependencies_(std::move(dependencies)), memoryAllocationId_(memoryAllocationId) {}

VulkanResourceObject::~VulkanResourceObject() {
    if (!lifetime_) return;
    std::lock_guard<std::mutex> lock(lifetime_->mutex);
    if (!lifetime_->alive || lifetime_->device == VK_NULL_HANDLE) {
        if (memoryAllocationId_ != 0 && lifetime_->memoryManager)
            (void)lifetime_->memoryManager->forget(memoryAllocationId_);
        return;
    }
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
    // Remove the accounting only after the VkDeviceMemory allocation is freed.
    if (memoryAllocationId_ != 0 && lifetime_->memoryManager)
        (void)lifetime_->memoryManager->forget(memoryAllocationId_);
}

bool VulkanDeviceResourceManager::initialize(std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (initialized_) return true;
    if (physicalDevice_ == VK_NULL_HANDLE || device_ == VK_NULL_HANDLE) {
        error = "vulkanDeviceResourceManagerInvalidDevice";
        return false;
    }
    if (!submissionTracker_.valid() ||
        submissionTracker_.reset() != PEANUTS_SUBMISSION_TRACKER_OK) {
        error = "vulkanSubmissionTrackerInitializationFailed";
        return false;
    }
    if (!pipelineCache_.initialize()) {
        error = "vulkanDeviceResourceManagerPipelineCacheInitializationFailed";
        return false;
    }
    inFlightResources_.clear();
    initialized_ = true;
    return true;
}

bool VulkanDeviceResourceManager::adoptResource(
    VulkanResourceKind kind, const VulkanResourceHandles& handles,
    const std::vector<VulkanResourceLease>& dependencies,
    VulkanResourceLease& output, std::string& error, uint64_t memoryAllocationId) {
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
            resourceLifetime_, kind, handles, dependencies, memoryAllocationId));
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
    VkMemoryRequirements requirements{};
    vkGetBufferMemoryRequirements(device_, buffer, &requirements);
    uint64_t allocationId = 0;
    if (!guestBuffers_.reserveExternalAllocation(
            requirements.size, allocationId, error)) {
        if (error.empty()) error = "vulkanBufferVramBudgetExceeded";
        else error = "vulkanBufferVramAdmissionFailed:" + error;
        return false;
    }
    VulkanResourceHandles h{}; h.buffer = buffer; h.memory = memory;
    if (!adoptResource(VulkanResourceKind::BufferAllocation, h, {}, output, error, allocationId)) {
        (void)resourceLifetime_->memoryManager->forget(allocationId);
        return false;
    }
    return true;
}

bool VulkanDeviceResourceManager::adoptImageAllocation(
    VkImage image, VkDeviceMemory memory, VulkanResourceLease& output,
    std::string& error) {
    if (!image || !memory) { error = "vulkanImageAllocationHandlesInvalid"; output.reset(); return false; }
    VkMemoryRequirements requirements{};
    vkGetImageMemoryRequirements(device_, image, &requirements);
    uint64_t allocationId = 0;
    if (!guestBuffers_.reserveExternalAllocation(
            requirements.size, allocationId, error)) {
        if (error.empty()) error = "vulkanImageVramBudgetExceeded";
        else error = "vulkanImageVramAdmissionFailed:" + error;
        return false;
    }
    VulkanResourceHandles h{}; h.image = image; h.memory = memory;
    if (!adoptResource(VulkanResourceKind::ImageAllocation, h, {}, output, error, allocationId)) {
        (void)resourceLifetime_->memoryManager->forget(allocationId);
        return false;
    }
    return true;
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

bool VulkanDeviceResourceManager::prepareResourceSubmission(
    uint64_t submissionSerial, const std::vector<VulkanResourceLease>& resources,
    std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (!initialized_) {
        error = "vulkanDeviceResourceManagerNotInitialized";
        return false;
    }
    if (!submissionTracker_.valid()) {
        error = "vulkanSubmissionTrackerUnavailable";
        return false;
    }

    std::vector<VulkanResourceLease> retained;
    try {
        retained.reserve(resources.size());
        for (const auto& resource : resources) {
            if (!resource || resource->lifetime_.get() != resourceLifetime_.get()) {
                error = "vulkanSubmissionResourceDeviceMismatch";
                return false;
            }
            if (std::find(retained.begin(), retained.end(), resource) == retained.end())
                retained.push_back(resource);
        }

        // Keep the real Vulkan owners in C++: shared_ptr leases destroy the
        // Vk objects only after Rust's serial tracker confirms fence completion.
        // Insert the owner list before publishing the reservation to Rust, and
        // roll it back if the Rust state machine rejects this serial.
        if (!retained.empty()) {
            const auto inserted = inFlightResources_.emplace(
                submissionSerial, std::move(retained));
            if (!inserted.second) {
                error = "vulkanSubmissionSerialAlreadyReserved";
                return false;
            }
        }
    } catch (const std::bad_alloc&) {
        inFlightResources_.erase(submissionSerial);
        error = "vulkanSubmissionResourceRetentionAllocationFailed";
        return false;
    }

    const int32_t status = submissionTracker_.prepare(submissionSerial);
    if (status != PEANUTS_SUBMISSION_TRACKER_OK) {
        inFlightResources_.erase(submissionSerial);
        error = status == PEANUTS_SUBMISSION_TRACKER_SERIAL_ALREADY_RESERVED
            ? "vulkanSubmissionSerialAlreadyReserved"
            : "vulkanResourceSubmissionSerialOutOfRange";
        return false;
    }
    return true;
}

bool VulkanDeviceResourceManager::commitResourceSubmission(
    uint64_t submissionSerial, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (!initialized_) {
        error = "vulkanDeviceResourceManagerNotInitialized";
        return false;
    }
    const int32_t status = submissionTracker_.commit(submissionSerial);
    if (status != PEANUTS_SUBMISSION_TRACKER_OK) {
        error = "vulkanSubmissionReservationNotFound";
        return false;
    }
    return true;
}

bool VulkanDeviceResourceManager::cancelPreparedResourceSubmission(
    uint64_t submissionSerial, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (!initialized_) {
        error = "vulkanDeviceResourceManagerNotInitialized";
        return false;
    }

    uint64_t completedWatermark = 0;
    const int32_t status = submissionTracker_.cancel(
        submissionSerial, completedWatermark);
    if (status != PEANUTS_SUBMISSION_TRACKER_OK) {
        error = "vulkanSubmissionReservationNotFound";
        return false;
    }
    inFlightResources_.erase(submissionSerial);
    guestBuffers_.collect(completedWatermark);
    return true;
}

bool VulkanDeviceResourceManager::markResourceSubmissionUsed(
    uint64_t submissionSerial, const std::vector<VulkanResourceLease>& resources,
    std::string& error) {
    if (!prepareResourceSubmission(submissionSerial, resources, error)) return false;
    if (commitResourceSubmission(submissionSerial, error)) return true;
    std::string ignored;
    (void)cancelPreparedResourceSubmission(submissionSerial, ignored);
    return false;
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
    const int32_t status = submissionTracker_.markUsed(submissionSerial);
    if (status != PEANUTS_SUBMISSION_TRACKER_OK) {
        error = "vulkanSubmissionSerialMustIncrease";
        return false;
    }
    markDrawSubmissionUsed(guestBuffers_, report, submissionSerial);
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

    uint64_t completedWatermark = 0;
    const int32_t status = submissionTracker_.complete(
        completedSubmissionSerial, completedWatermark);
    switch (status) {
        case PEANUTS_SUBMISSION_TRACKER_OK:
            break;
        case PEANUTS_SUBMISSION_TRACKER_COMPLETION_FOR_PREPARED:
            error = "vulkanCompletionForPreparedSubmission";
            return false;
        case PEANUTS_SUBMISSION_TRACKER_COMPLETION_OUT_OF_RANGE:
            error = "vulkanCompletedSubmissionSerialOutOfRange";
            return false;
        case PEANUTS_SUBMISSION_TRACKER_COMPLETION_FOR_UNSUBMITTED:
            error = "vulkanCompletionForUnsubmittedSerial";
            return false;
        default:
            error = "vulkanSubmissionTrackerCompletionFailed";
            return false;
    }

    // Retire only this submission's retained Vulkan owners. The Rust tracker
    // returns a separate contiguous watermark for guest-buffer cache collection.
    inFlightResources_.erase(completedSubmissionSerial);
    guestBuffers_.collect(completedWatermark);
    return true;
}

bool VulkanDeviceResourceManager::resetAfterDeviceIdle(std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (device_ == VK_NULL_HANDLE) {
        error = "vulkanDeviceResourceManagerInvalidDevice";
        return false;
    }
    // A prepared reservation is between host-side retention and queue
    // acceptance. vkDeviceWaitIdle cannot cover a submission that has not
    // reached vkQueueSubmit yet. The manager mutex also blocks new prepares.
    if (submissionTracker_.hasPrepared()) {
        error = "vulkanPreparedResourceSubmissionsStillOwned";
        return false;
    }
    const VkResult idle = vkDeviceWaitIdle(device_);
    if (idle != VK_SUCCESS) {
        error = "vulkanDeviceWaitIdle:" + std::to_string(idle);
        return false;
    }

    uint64_t completedWatermark = 0;
    const int32_t idleStatus =
        submissionTracker_.completeAllAfterDeviceIdle(completedWatermark);
    if (idleStatus != PEANUTS_SUBMISSION_TRACKER_OK) {
        error = idleStatus == PEANUTS_SUBMISSION_TRACKER_PREPARED_SUBMISSIONS_REMAIN
            ? "vulkanPreparedResourceSubmissionsStillOwned"
            : "vulkanSubmissionTrackerDeviceIdleCompletionFailed";
        return false;
    }

    // Device idle is a stronger proof than individual fences and closes any
    // serial gaps. C++ releases the actual Vk-resource leases after Rust marks
    // every accepted submission complete.
    inFlightResources_.clear();
    guestBuffers_.collect(completedWatermark);
    if (resourceLifetime_ && resourceLifetime_.use_count() != 1) {
        error = "vulkanOwnedResourceLeasesStillOwned";
        return false;
    }
    if (!guestBuffers_.reset()) {
        error = "vulkanGuestBufferLeasesStillOwned";
        return false;
    }
    pipelineCache_.reset();
    if (submissionTracker_.reset() != PEANUTS_SUBMISSION_TRACKER_OK) {
        error = "vulkanSubmissionTrackerResetFailed";
        return false;
    }
    initialized_ = false;
    return true;
}

uint64_t VulkanDeviceResourceManager::lastSubmittedSerial() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return submissionTracker_.lastSubmittedSerial();
}

uint64_t VulkanDeviceResourceManager::completedSerial() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return submissionTracker_.completedSerial();
}

bool VulkanDeviceResourceManager::initialized() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return initialized_;
}

bool VulkanDeviceResourceManager::trimAllForMemoryPressure(
    uint64_t targetBytes, size_t& evictedEntries, uint64_t& freedBytes,
    std::string& error) {
    evictedEntries = 0;
    freedBytes = 0;
    error.clear();
    std::lock_guard<std::mutex> registryLock(g_resourceManagerRegistryMutex);
    for (VulkanDeviceResourceManager* manager : g_resourceManagerRegistry) {
        if (!manager) continue;
        size_t evicted = 0;
        uint64_t freed = 0;
        std::string localError;
        const bool trimmed = manager->guestBuffers_.trimToTarget(
            targetBytes, evicted, freed, localError);
        // Preserve partial reclaim metrics even when pinned or in-flight
        // resources prevent the full target from being reached.
        evictedEntries += evicted;
        freedBytes += freed;
        if (!trimmed) {
            if (error.empty()) error = localError;
            continue;
        }
    }
    return error.empty();
}

} // namespace peanuts::vulkan
