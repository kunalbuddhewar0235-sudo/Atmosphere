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
    if (!pipelineCache_.initialize()) {
        error = "vulkanDeviceResourceManagerPipelineCacheInitializationFailed";
        return false;
    }
    inFlightResources_.clear();
    outstandingSubmissions_.clear();
    preparedSubmissions_.clear();
    completedOutOfOrder_.clear();
    lastSubmittedSerial_ = 0;
    completedSerial_ = 0;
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
    if (submissionSerial == 0 || submissionSerial <= completedSerial_ ||
        outstandingSubmissions_.find(submissionSerial) != outstandingSubmissions_.end() ||
        completedOutOfOrder_.find(submissionSerial) != completedOutOfOrder_.end()) {
        error = "vulkanResourceSubmissionSerialOutOfRange";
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

        const auto outstanding = outstandingSubmissions_.insert(submissionSerial);
        if (!outstanding.second) {
            error = "vulkanSubmissionSerialAlreadyReserved";
            return false;
        }
        try {
            const auto prepared = preparedSubmissions_.insert(submissionSerial);
            if (!prepared.second) {
                outstandingSubmissions_.erase(submissionSerial);
                error = "vulkanSubmissionSerialAlreadyPrepared";
                return false;
            }
            if (!retained.empty())
                inFlightResources_.emplace(submissionSerial, std::move(retained));
        } catch (...) {
            preparedSubmissions_.erase(submissionSerial);
            outstandingSubmissions_.erase(submissionSerial);
            inFlightResources_.erase(submissionSerial);
            throw;
        }
    } catch (const std::bad_alloc&) {
        error = "vulkanSubmissionResourceRetentionAllocationFailed";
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
    const auto prepared = preparedSubmissions_.find(submissionSerial);
    if (prepared == preparedSubmissions_.end() ||
        outstandingSubmissions_.find(submissionSerial) == outstandingSubmissions_.end()) {
        error = "vulkanSubmissionReservationNotFound";
        return false;
    }
    preparedSubmissions_.erase(prepared);
    if (submissionSerial > lastSubmittedSerial_) lastSubmittedSerial_ = submissionSerial;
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
    const auto prepared = preparedSubmissions_.find(submissionSerial);
    if (prepared == preparedSubmissions_.end()) {
        error = "vulkanSubmissionReservationNotFound";
        return false;
    }

    // If a higher serial has already been accepted, cancelling this reservation
    // closes a real serial gap. Otherwise the serial can safely be reused.
    if (submissionSerial <= lastSubmittedSerial_) {
        try {
            completedOutOfOrder_.insert(submissionSerial);
        } catch (const std::bad_alloc&) {
            error = "vulkanCancelledSubmissionTrackingAllocationFailed";
            return false;
        }
    }
    preparedSubmissions_.erase(prepared);
    outstandingSubmissions_.erase(submissionSerial);
    inFlightResources_.erase(submissionSerial);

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
    const bool alreadyCommitted = submissionSerial != 0 &&
        outstandingSubmissions_.find(submissionSerial) != outstandingSubmissions_.end() &&
        preparedSubmissions_.find(submissionSerial) == preparedSubmissions_.end();
    if (submissionSerial == 0 || submissionSerial <= completedSerial_ ||
        preparedSubmissions_.find(submissionSerial) != preparedSubmissions_.end() ||
        (submissionSerial <= lastSubmittedSerial_ && !alreadyCommitted)) {
        error = "vulkanSubmissionSerialMustIncrease";
        return false;
    }
    if (!alreadyCommitted) {
        try {
            outstandingSubmissions_.insert(submissionSerial);
        } catch (const std::bad_alloc&) {
            error = "vulkanSubmissionRegistrationAllocationFailed";
            return false;
        }
    }
    markDrawSubmissionUsed(guestBuffers_, report, submissionSerial);
    if (submissionSerial > lastSubmittedSerial_) lastSubmittedSerial_ = submissionSerial;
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
    if (preparedSubmissions_.find(completedSubmissionSerial) != preparedSubmissions_.end()) {
        error = "vulkanCompletionForPreparedSubmission";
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
    // A prepared reservation is between host-side retention and queue
    // acceptance. vkDeviceWaitIdle cannot cover a submission that has not
    // reached vkQueueSubmit yet, so reset must not release these leases.
    // The manager mutex prevents a new prepare from racing past this guard.
    if (!preparedSubmissions_.empty()) {
        error = "vulkanPreparedResourceSubmissionsStillOwned";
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
    preparedSubmissions_.clear();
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
