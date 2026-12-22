#pragma once
#include "vulkan_draw_recorder.h"
#include "vulkan_guest_buffer_cache.h"
#include "vulkan_pipeline_cache.h"
#include "peanuts_vulkan_submission_tracker.h"
#include "peanuts_vulkan_resource_registry.h"
#include <cstdint>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <vector>
#include <utility>
namespace peanuts::vulkan {
struct VulkanResourceDeviceLifetime {
    VulkanResourceDeviceLifetime(VkDevice value, SharedVramMemoryManager manager)
        : device(value), memoryManager(std::move(manager)) {}
    std::mutex mutex;
    VkDevice device = VK_NULL_HANDLE;
    bool alive = true;
    SharedVramMemoryManager memoryManager;
};
class VulkanResourceObject;
using VulkanResourceLease = std::shared_ptr<VulkanResourceObject>;
enum class VulkanResourceKind : uint8_t {
    BufferAllocation, ImageAllocation, ImageView, Sampler, RenderPass,
    Framebuffer, DescriptorBundle
};
struct VulkanResourceHandles {
    VkBuffer buffer = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    VkImage image = VK_NULL_HANDLE;
    VkImageView imageView = VK_NULL_HANDLE;
    VkSampler sampler = VK_NULL_HANDLE;
    VkRenderPass renderPass = VK_NULL_HANDLE;
    VkFramebuffer framebuffer = VK_NULL_HANDLE;
    VkDescriptorSetLayout descriptorSetLayout = VK_NULL_HANDLE;
    VkDescriptorPool descriptorPool = VK_NULL_HANDLE;
    VkDescriptorSet descriptorSet = VK_NULL_HANDLE;
};
class VulkanResourceObject {
public:
    ~VulkanResourceObject();
    VulkanResourceObject(const VulkanResourceObject&) = delete;
    VulkanResourceObject& operator=(const VulkanResourceObject&) = delete;
    VulkanResourceKind kind() const { return kind_; }
    const VulkanResourceHandles& handles() const { return handles_; }
private:
    friend class VulkanDeviceResourceManager;
    VulkanResourceObject(std::shared_ptr<VulkanResourceDeviceLifetime> lifetime,
                         std::shared_ptr<VulkanResourceRegistry> registry,
                         uint64_t registryId, VulkanResourceKind kind,
                         VulkanResourceHandles handles,
                         std::vector<VulkanResourceLease> dependencies,
                         uint64_t memoryAllocationId);
    std::shared_ptr<VulkanResourceDeviceLifetime> lifetime_;
    std::shared_ptr<VulkanResourceRegistry> registry_;
    uint64_t registryId_ = 0;
    VulkanResourceKind kind_;
    VulkanResourceHandles handles_{};
    std::vector<VulkanResourceLease> dependencies_;
    uint64_t memoryAllocationId_ = 0;
};
// Device-scoped owner for reusable guest buffers, pipeline cache, and typed
// image/texture/render-target/descriptor lifetime groups. VkDevice is borrowed.
// Reserve resource leases before queue submission, commit only after the queue
// accepts the work, and collect only after the matching fence (or a stronger
// device-idle completion proof) has confirmed that submission is finished.
class VulkanDeviceResourceManager {
public:
    VulkanDeviceResourceManager(VkInstance instance, VkPhysicalDevice physicalDevice,
        VkDevice device, uint64_t maxGuestBufferBytes = kDefaultVramBudgetBytes);
    VulkanDeviceResourceManager(VkPhysicalDevice physicalDevice, VkDevice device,
        uint64_t maxGuestBufferBytes = kDefaultVramBudgetBytes);
    ~VulkanDeviceResourceManager();
    VulkanDeviceResourceManager(const VulkanDeviceResourceManager&) = delete;
    VulkanDeviceResourceManager& operator=(const VulkanDeviceResourceManager&) = delete;
    bool initialize(std::string& error);
    GuestBufferCache& guestBuffers() { return guestBuffers_; }
    PipelineCache& pipelines() { return pipelineCache_; }
    bool adoptBufferAllocation(VkBuffer buffer, VkDeviceMemory memory,
        VulkanResourceLease& output, std::string& error);
    bool adoptImageAllocation(VkImage image, VkDeviceMemory memory,
        VulkanResourceLease& output, std::string& error);
    bool adoptImageView(VkImageView view,
        const std::vector<VulkanResourceLease>& dependencies,
        VulkanResourceLease& output, std::string& error);
    bool adoptSampler(VkSampler sampler, VulkanResourceLease& output, std::string& error);
    bool adoptRenderPass(VkRenderPass renderPass, VulkanResourceLease& output, std::string& error);
    bool adoptFramebuffer(VkFramebuffer framebuffer,
        const std::vector<VulkanResourceLease>& dependencies,
        VulkanResourceLease& output, std::string& error);
    bool adoptDescriptorBundle(VkDescriptorPool pool, VkDescriptorSetLayout layout,
        VkDescriptorSet set, const std::vector<VulkanResourceLease>& dependencies,
        VulkanResourceLease& output, std::string& error);
    // Reserve and retain resource leases before vkQueueSubmit. Commit only after
    // the queue accepts the submission; cancel if the submission is not accepted.
    bool prepareResourceSubmission(uint64_t submissionSerial,
        const std::vector<VulkanResourceLease>& resources, std::string& error);
    bool commitResourceSubmission(uint64_t submissionSerial, std::string& error);
    bool cancelPreparedResourceSubmission(uint64_t submissionSerial, std::string& error);
    bool markResourceSubmissionUsed(uint64_t submissionSerial,
        const std::vector<VulkanResourceLease>& resources, std::string& error);
    bool markSubmissionUsed(const DrawRecordingReport& report,
        uint64_t submissionSerial, std::string& error);
    bool collectCompletedSubmission(uint64_t completedSubmissionSerial, std::string& error);
    bool resetAfterDeviceIdle(std::string& error);
    uint64_t lastSubmittedSerial() const;
    uint64_t completedSerial() const;
    bool resourceRegistryStats(PeanutsVulkanResourceRegistryStats& output) const;
    bool initialized() const;
    // Android onTrimMemory bridge: trim safe cache resources for every active
    // device manager without disturbing in-flight or externally leased buffers.
    static bool trimAllForMemoryPressure(uint64_t targetBytes,
        size_t& evictedEntries, uint64_t& freedBytes, std::string& error);
private:
    bool adoptResource(VulkanResourceKind kind, const VulkanResourceHandles& handles,
        const std::vector<VulkanResourceLease>& dependencies,
        VulkanResourceLease& output, std::string& error,
        uint64_t memoryAllocationId = 0);
    VkPhysicalDevice physicalDevice_ = VK_NULL_HANDLE;
    VkDevice device_ = VK_NULL_HANDLE;
    std::shared_ptr<VulkanResourceDeviceLifetime> resourceLifetime_;
    std::shared_ptr<VulkanResourceRegistry> resourceRegistry_;
    GuestBufferCache guestBuffers_;
    PipelineCache pipelineCache_;
    VulkanSubmissionTracker submissionTracker_;
    std::map<uint64_t, std::vector<VulkanResourceLease>> inFlightResources_;
    mutable std::mutex mutex_;
    bool initialized_ = false;
};
} // namespace peanuts::vulkan
