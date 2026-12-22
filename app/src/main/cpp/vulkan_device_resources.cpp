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
    : VulkanDeviceResourceManager(
          VK_NULL_HANDLE, physicalDevice, device, maxGuestBufferBytes) {}

VulkanDeviceResourceManager::VulkanDeviceResourceManager(
    VkInstance instance, VkPhysicalDevice physicalDevice, VkDevice device,
    uint64_t maxGuestBufferBytes)
    : physicalDevice_(physicalDevice),
      device_(device),
      resourceLifetime_(std::make_shared<VulkanResourceDeviceLifetime>(
          device, std::make_shared<VramMemoryManager>(maxGuestBufferBytes))),
      resourceRegistry_(std::make_shared<VulkanResourceRegistry>()),
      guestBuffers_(instance, physicalDevice, device, maxGuestBufferBytes,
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
    std::shared_ptr<VulkanResourceRegistry> registry, uint64_t registryId,
    VulkanResourceKind kind, VulkanResourceHandles handles,
    std::vector<VulkanResourceLease> dependencies, uint64_t memoryAllocationId)
    : lifetime_(std::move(lifetime)), registry_(std::move(registry)),
      registryId_(registryId), kind_(kind), handles_(handles),
      dependencies_(std::move(dependencies)), memoryAllocationId_(memoryAllocationId) {}

VulkanResourceObject::~VulkanResourceObject() {
    if (lifetime_) {
        std::lock_guard<std::mutex> lock(lifetime_->mutex);
        if (!lifetime_->alive || lifetime_->device == VK_NULL_HANDLE) {
            if (memoryAllocationId_ != 0 && lifetime_->memoryManager)
                (void)lifetime_->memoryManager->forget(memoryAllocationId_);
        } else {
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
                    if (handles_.descriptorPool)
                        vkDestroyDescriptorPool(device, handles_.descriptorPool, nullptr);
                    if (handles_.descriptorSetLayout)
                        vkDestroyDescriptorSetLayout(device, handles_.descriptorSetLayout, nullptr);
                    break;
            }
            // Remove accounting only after the backing VkDeviceMemory is freed.
            if (memoryAllocationId_ != 0 && lifetime_->memoryManager)
                (void)lifetime_->memoryManager->forget(memoryAllocationId_);
        }
    }

    // Retire metadata after destroying this object's Vk handles, but before
    // dependencies_ releases its C++ shared_ptr references at member teardown.
    if (registry_ && registryId_ != 0)
        (void)registry_->release(registryId_);
}

bool VulkanDeviceResourceManager::initialize(std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (initialized_) return true;
    if (physicalDevice_ == VK_NULL_HANDLE || device_ == VK_NULL_HANDLE) {
        error = "vulkanDeviceResourceManagerInvalidDevice";
        return false;
    }
    if (!resourceRegistry_ || !resourceRegistry_->valid()) {
        error = "vulkanResourceRegistryInitializationFailed";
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
    if (!initialized_ || !resourceLifetime_ || !resourceRegistry_ ||
        !resourceRegistry_->valid()) {
        error = "vulkanDeviceResourceManagerNotInitialized";
        return false;
    }

    if (dependencies.size() > 64) {
        error = "vulkanResourceDependencyLimitExceeded";
        return false;
    }
    std::vector<VulkanResourceLease> retainedDependencies;
    std::vector<uint64_t> dependencyIds;
    try {
        retainedDependencies.reserve(dependencies.size());
        dependencyIds.reserve(dependencies.size());
        for (const auto& dependency : dependencies) {
            if (!dependency || dependency->lifetime_.get() != resourceLifetime_.get() ||
                dependency->registry_.get() != resourceRegistry_.get()) {
                error = "vulkanResourceDependencyDeviceMismatch";
                return false;
            }
            if (std::find(retainedDependencies.begin(), retainedDependencies.end(),
                          dependency) != retainedDependencies.end()) {
                error = "vulkanResourceDependencyDuplicate";
                return false;
            }
            if (resourceRegistry_->validate(dependency->registryId_) !=
                PEANUTS_RESOURCE_REGISTRY_OK) {
                error = "vulkanResourceDependencyRegistryIdStale";
                return false;
            }
            retainedDependencies.push_back(dependency);
            dependencyIds.push_back(dependency->registryId_);
        }
    } catch (const std::bad_alloc&) {
        error = "vulkanResourceDependencyMetadataAllocationFailed";
        return false;
    }

    {
        std::lock_guard<std::mutex> lifetimeLock(resourceLifetime_->mutex);
        if (!resourceLifetime_->alive || resourceLifetime_->device != device_) {
            error = "vulkanResourceDeviceLifetimeExpired";
            return false;
        }
    }

    uint64_t registryId = 0;
    const int32_t registryStatus = resourceRegistry_->registerResource(
        static_cast<uint32_t>(kind) + 1u, dependencyIds, registryId);
    if (registryStatus != PEANUTS_RESOURCE_REGISTRY_OK) {
        error = "vulkanResourceRegistryRegistrationFailed:" +
                std::to_string(registryStatus);
        return false;
    }

    try {
        output = VulkanResourceLease(new VulkanResourceObject(
            resourceLifetime_, resourceRegistry_, registryId, kind, handles,
            std::move(retainedDependencies), memoryAllocationId));
    } catch (const std::bad_alloc&) {
        (void)resourceRegistry_->release(registryId);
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
    if (!submissionTracker_.valid() || !resourceRegistry_ ||
        !resourceRegistry_->valid()) {
        error = "vulkanSubmissionTrackerOrResourceRegistryUnavailable";
        return false;
    }

    std::vector<VulkanResourceLease> retained;
    std::vector<uint64_t> resourceIds;
    try {
        retained.reserve(resources.size());
        resourceIds.reserve(resources.size());
        for (const auto& resource : resources) {
            if (!resource || resource->lifetime_.get() != resourceLifetime_.get() ||
                resource->registry_.get() != resourceRegistry_.get()) {
                error = "vulkanSubmissionResourceDeviceMismatch";
                return false;
            }
            if (std::find(retained.begin(), retained.end(), resource) == retained.end()) {
                if (resourceRegistry_->validate(resource->registryId_) !=
                    PEANUTS_RESOURCE_REGISTRY_OK) {
                    error = "vulkanSubmissionResourceRegistryIdStale";
                    return false;
                }
                retained.push_back(resource);
                resourceIds.push_back(resource->registryId_);
            }
        }
    } catch (const std::bad_alloc&) {
        error = "vulkanSubmissionResourceRetentionAllocationFailed";
        return false;
    }

    // Retain the actual Vulkan owners before acquiring Rust pins. If map
    // insertion fails, no pin exists yet; once inserted, the owner list remains
    // available for rollback or device-idle recovery.
    try {
        if (!retained.empty()) {
            const auto inserted = inFlightResources_.emplace(
                submissionSerial, std::move(retained));
            if (!inserted.second) {
                error = "vulkanSubmissionSerialAlreadyReserved";
                return false;
            }
        }
    } catch (const std::bad_alloc&) {
        error = "vulkanSubmissionResourceRetentionAllocationFailed";
        return false;
    }

    // The Rust registry independently pins every referenced resource before
    // queue submission. Its batch operation is all-or-nothing, so a failed
    // prepare cannot leave only part of a draw's resource graph pinned.
    const int32_t pinStatus = resourceRegistry_->pinMany(
        resourceIds, PEANUTS_RESOURCE_PIN_IN_FLIGHT);
    if (pinStatus != PEANUTS_RESOURCE_REGISTRY_OK) {
        inFlightResources_.erase(submissionSerial);
        error = "vulkanSubmissionResourcePinFailed:" + std::to_string(pinStatus);
        return false;
    }

    const int32_t status = submissionTracker_.prepare(submissionSerial);
    if (status != PEANUTS_SUBMISSION_TRACKER_OK) {
        const int32_t rollbackStatus = resourceRegistry_->unpinMany(
            resourceIds, PEANUTS_RESOURCE_PIN_IN_FLIGHT);
        if (rollbackStatus == PEANUTS_RESOURCE_REGISTRY_OK) {
            inFlightResources_.erase(submissionSerial);
        } else {
            // Keep the shared_ptr owners if rollback itself failed. A later
            // device-idle cleanup can retry the exact batch without freeing
            // any Vk object whose registry pin might still be present.
            error = "vulkanSubmissionResourcePinRollbackFailed:" +
                    std::to_string(rollbackStatus);
            return false;
        }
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

    const auto found = inFlightResources_.find(submissionSerial);
    std::vector<uint64_t> resourceIds;
    if (found != inFlightResources_.end()) {
        try {
            resourceIds.reserve(found->second.size());
            for (const auto& resource : found->second)
                resourceIds.push_back(resource->registryId_);
        } catch (const std::bad_alloc&) {
            error = "vulkanSubmissionResourceUnpinMetadataAllocationFailed";
            return false;
        }
        // Release pins before mutating the serial tracker. If either metadata
        // allocation or the atomic Rust unpin fails, the prepared reservation
        // and all C++ owners remain intact and this exact cancellation is retryable.
        const int32_t unpinStatus = resourceRegistry_->unpinMany(
            resourceIds, PEANUTS_RESOURCE_PIN_IN_FLIGHT);
        if (unpinStatus != PEANUTS_RESOURCE_REGISTRY_OK) {
            error = "vulkanSubmissionResourceUnpinFailed:" +
                    std::to_string(unpinStatus);
            return false;
        }
    }

    uint64_t completedWatermark = 0;
    const int32_t status = submissionTracker_.cancel(
        submissionSerial, completedWatermark);
    if (status != PEANUTS_SUBMISSION_TRACKER_OK) {
        if (found != inFlightResources_.end()) {
            const int32_t rollbackStatus = resourceRegistry_->pinMany(
                resourceIds, PEANUTS_RESOURCE_PIN_IN_FLIGHT);
            if (rollbackStatus != PEANUTS_RESOURCE_REGISTRY_OK) {
                error = "vulkanSubmissionResourcePinRollbackFailed:" +
                        std::to_string(rollbackStatus);
                return false;
            }
        }
        error = "vulkanSubmissionReservationNotFound";
        return false;
    }

    if (found != inFlightResources_.end())
        inFlightResources_.erase(found);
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

    const auto found = inFlightResources_.find(completedSubmissionSerial);
    std::vector<uint64_t> resourceIds;
    if (found != inFlightResources_.end()) {
        try {
            resourceIds.reserve(found->second.size());
            for (const auto& resource : found->second)
                resourceIds.push_back(resource->registryId_);
        } catch (const std::bad_alloc&) {
            error = "vulkanSubmissionResourceUnpinMetadataAllocationFailed";
            return false;
        }
        // Keep the tracker and C++ lease map retryable if batch unpin fails.
        // Shared owners remain in inFlightResources_ until both operations pass.
        const int32_t unpinStatus = resourceRegistry_->unpinMany(
            resourceIds, PEANUTS_RESOURCE_PIN_IN_FLIGHT);
        if (unpinStatus != PEANUTS_RESOURCE_REGISTRY_OK) {
            error = "vulkanSubmissionResourceUnpinFailed:" +
                    std::to_string(unpinStatus);
            return false;
        }
    }

    uint64_t completedWatermark = 0;
    const int32_t status = submissionTracker_.complete(
        completedSubmissionSerial, completedWatermark);
    switch (status) {
        case PEANUTS_SUBMISSION_TRACKER_OK:
            break;
        case PEANUTS_SUBMISSION_TRACKER_COMPLETION_FOR_PREPARED:
            error = "vulkanCompletionForPreparedSubmission";
            break;
        case PEANUTS_SUBMISSION_TRACKER_COMPLETION_OUT_OF_RANGE:
            error = "vulkanCompletedSubmissionSerialOutOfRange";
            break;
        case PEANUTS_SUBMISSION_TRACKER_COMPLETION_FOR_UNSUBMITTED:
            error = "vulkanCompletionForUnsubmittedSerial";
            break;
        default:
            error = "vulkanSubmissionTrackerCompletionFailed";
            break;
    }
    if (status != PEANUTS_SUBMISSION_TRACKER_OK) {
        // The tracker rejected completion without changing its state. Restore
        // the pins so the caller can correct the serial and safely retry.
        if (found != inFlightResources_.end()) {
            const int32_t rollbackStatus = resourceRegistry_->pinMany(
                resourceIds, PEANUTS_RESOURCE_PIN_IN_FLIGHT);
            if (rollbackStatus != PEANUTS_RESOURCE_REGISTRY_OK) {
                error += ":resourcePinRollbackFailed:" +
                         std::to_string(rollbackStatus);
            }
        }
        return false;
    }

    if (found != inFlightResources_.end())
        inFlightResources_.erase(found);
    // The Rust tracker returns a separate contiguous watermark for guest-buffer cache collection.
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
    // serial gaps. Remove each serial's Rust in-flight pins before releasing
    // the matching C++ Vk-resource owners. Erase only successfully unpinned
    // entries, so a failed batch remains available for a later cleanup retry.
    for (auto it = inFlightResources_.begin(); it != inFlightResources_.end();) {
        std::vector<uint64_t> resourceIds;
        try {
            resourceIds.reserve(it->second.size());
            for (const auto& resource : it->second)
                resourceIds.push_back(resource->registryId_);
        } catch (const std::bad_alloc&) {
            error = "vulkanDeviceIdleResourceUnpinMetadataAllocationFailed";
            return false;
        }
        const int32_t unpinStatus = resourceRegistry_->unpinMany(
            resourceIds, PEANUTS_RESOURCE_PIN_IN_FLIGHT);
        if (unpinStatus != PEANUTS_RESOURCE_REGISTRY_OK) {
            error = "vulkanDeviceIdleResourceUnpinFailed:" +
                    std::to_string(unpinStatus);
            return false;
        }
        it = inFlightResources_.erase(it);
    }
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

bool VulkanDeviceResourceManager::resourceRegistryStats(
    PeanutsVulkanResourceRegistryStats& output) const {
    std::lock_guard<std::mutex> lock(mutex_);
    return resourceRegistry_ && resourceRegistry_->stats(output);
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
