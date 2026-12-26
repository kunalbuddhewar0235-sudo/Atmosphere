#include <jni.h>
#include "vulkan_device_resources.h"
#include <vulkan/vulkan.h>
#include <array>
#include <cstdint>
#include <memory>
#include <sstream>
#include <string>
#include <vector>

namespace {
using peanuts::vulkan::VulkanDeviceResourceManager;
using peanuts::vulkan::VulkanResourceLease;
using peanuts::vulkan::VulkanResourceObject;

struct StressResources {
    VulkanResourceLease buffer, image, view, sampler, renderPass, framebuffer, descriptor;
    VkBuffer rawBuffer = VK_NULL_HANDLE;
    VkDeviceMemory rawBufferMemory = VK_NULL_HANDLE;
    VkImage rawImage = VK_NULL_HANDLE;
    VkDeviceMemory rawImageMemory = VK_NULL_HANDLE;
    VkImageView rawView = VK_NULL_HANDLE;
    VkSampler rawSampler = VK_NULL_HANDLE;
    VkRenderPass rawRenderPass = VK_NULL_HANDLE;
    VkFramebuffer rawFramebuffer = VK_NULL_HANDLE;
    VkDescriptorSetLayout rawSetLayout = VK_NULL_HANDLE;
    VkDescriptorPool rawDescriptorPool = VK_NULL_HANDLE;
    VkDescriptorSet rawDescriptorSet = VK_NULL_HANDLE;
};

struct WeakStressResources {
    std::array<std::weak_ptr<VulkanResourceObject>, 7> leases;
    explicit WeakStressResources(const StressResources& r)
        : leases{r.buffer, r.image, r.view, r.sampler, r.renderPass, r.framebuffer, r.descriptor} {}
    bool allAlive() const {
        for (const auto& lease : leases) if (lease.expired()) return false;
        return true;
    }
    bool allExpired() const {
        for (const auto& lease : leases) if (!lease.expired()) return false;
        return true;
    }
};

void releaseStressLeases(StressResources& r) {
    r.descriptor.reset();
    r.framebuffer.reset();
    r.view.reset();
    r.sampler.reset();
    r.renderPass.reset();
    r.image.reset();
    r.buffer.reset();
}

void destroyUnadoptedStressHandles(VkDevice d, StressResources& r) {
    if (!d) return;
    if (r.rawFramebuffer) vkDestroyFramebuffer(d, r.rawFramebuffer, nullptr);
    if (r.rawDescriptorPool) vkDestroyDescriptorPool(d, r.rawDescriptorPool, nullptr);
    if (r.rawSetLayout) vkDestroyDescriptorSetLayout(d, r.rawSetLayout, nullptr);
    if (r.rawSampler) vkDestroySampler(d, r.rawSampler, nullptr);
    if (r.rawView) vkDestroyImageView(d, r.rawView, nullptr);
    if (r.rawRenderPass) vkDestroyRenderPass(d, r.rawRenderPass, nullptr);
    if (r.rawImage) vkDestroyImage(d, r.rawImage, nullptr);
    if (r.rawImageMemory) vkFreeMemory(d, r.rawImageMemory, nullptr);
    if (r.rawBuffer) vkDestroyBuffer(d, r.rawBuffer, nullptr);
    if (r.rawBufferMemory) vkFreeMemory(d, r.rawBufferMemory, nullptr);
    r = {};
}

bool chooseStressMemoryType(const VkPhysicalDeviceMemoryProperties& p,
                            uint32_t bits, VkMemoryPropertyFlags preferred,
                            uint32_t& selected) {
    int fallback = -1;
    for (uint32_t i = 0; i < p.memoryTypeCount; ++i) {
        if ((bits & (1u << i)) == 0) continue;
        const VkMemoryPropertyFlags flags = p.memoryTypes[i].propertyFlags;
        if ((flags & preferred) == preferred) { selected = i; return true; }
        if (fallback < 0) fallback = static_cast<int>(i);
    }
    if (fallback < 0) return false;
    selected = static_cast<uint32_t>(fallback);
    return true;
}

std::string stressFailureJson(const char* stage, VkResult result,
                              uint32_t cycles, uint32_t passed, uint32_t requested) {
    std::ostringstream out;
    out << "{\"ok\":false,\"stage\":\"" << stage
        << "\",\"vkResult\":" << static_cast<int32_t>(result)
        << ",\"cyclesCompleted\":" << cycles << ",\"cyclesRequested\":32"
        << ",\"checksPassed\":" << passed << ",\"checksRequested\":" << requested << "}";
    return out.str();
}
} // namespace

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runDeviceResourceLifetimeStressTest(
    JNIEnv* env, jobject) {
    constexpr uint32_t kCycles = 32;
    constexpr VkDeviceSize kBufferBytes = 256;
    constexpr uint32_t kWidth = 8, kHeight = 8;
    constexpr uint32_t kChecksRequested = 4 + kCycles * 4;

    VkInstance instance = VK_NULL_HANDLE;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkQueue queue = VK_NULL_HANDLE;
    VkCommandPool commandPool = VK_NULL_HANDLE;
    VkCommandBuffer activeCommand = VK_NULL_HANDLE;
    VkFence activeFence = VK_NULL_HANDLE;
    VkSampler guardSampler = VK_NULL_HANDLE;
    VulkanResourceLease guardLease;
    uint32_t queueFamily = 0, cyclesCompleted = 0, checksPassed = 0;
    VkPhysicalDeviceMemoryProperties memoryProperties{};
    StressResources active;
    std::unique_ptr<VulkanDeviceResourceManager> resources;
    std::unique_ptr<VulkanDeviceResourceManager> foreignManager;

    auto cleanup = [&]() {
        if (device) (void)vkDeviceWaitIdle(device);
        releaseStressLeases(active);
        guardLease.reset();
        if (guardSampler && device) vkDestroySampler(device, guardSampler, nullptr);
        guardSampler = VK_NULL_HANDLE;
        destroyUnadoptedStressHandles(device, active);
        if (activeFence && device) vkDestroyFence(device, activeFence, nullptr);
        activeFence = VK_NULL_HANDLE;
        activeCommand = VK_NULL_HANDLE;
        if (foreignManager) {
            std::string ignored;
            (void)foreignManager->resetAfterDeviceIdle(ignored);
            foreignManager.reset();
        }
        if (resources) {
            std::string ignored;
            (void)resources->resetAfterDeviceIdle(ignored);
            resources.reset();
        }
        if (commandPool && device) vkDestroyCommandPool(device, commandPool, nullptr);
        commandPool = VK_NULL_HANDLE;
        if (device) vkDestroyDevice(device, nullptr);
        device = VK_NULL_HANDLE;
        if (instance) vkDestroyInstance(instance, nullptr);
        instance = VK_NULL_HANDLE;
    };
    auto fail = [&](const char* stage, VkResult result) -> jstring {
        const std::string json = stressFailureJson(stage, result, cyclesCompleted,
                                                    checksPassed, kChecksRequested);
        cleanup();
        return env->NewStringUTF(json.c_str());
    };

    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "Peanuts Vulkan Resource Lifetime Stress";
    app.apiVersion = VK_API_VERSION_1_0;
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    VkResult result = vkCreateInstance(&ici, nullptr, &instance);
    if (result != VK_SUCCESS) return fail("vkCreateInstance", result);

    uint32_t physicalCount = 0;
    result = vkEnumeratePhysicalDevices(instance, &physicalCount, nullptr);
    if (result != VK_SUCCESS || physicalCount == 0)
        return fail("vkEnumeratePhysicalDevices", result == VK_SUCCESS
            ? VK_ERROR_INITIALIZATION_FAILED : result);
    std::vector<VkPhysicalDevice> physicalDevices(physicalCount);
    result = vkEnumeratePhysicalDevices(instance, &physicalCount, physicalDevices.data());
    if (result != VK_SUCCESS) return fail("vkEnumeratePhysicalDevices", result);
    physical = physicalDevices.front();
    vkGetPhysicalDeviceMemoryProperties(physical, &memoryProperties);

    uint32_t queueCount = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &queueCount, nullptr);
    std::vector<VkQueueFamilyProperties> queueProperties(queueCount);
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &queueCount, queueProperties.data());
    bool queueFound = false;
    for (uint32_t i = 0; i < queueCount; ++i) {
        const VkQueueFlags flags = queueProperties[i].queueFlags;
        if (queueProperties[i].queueCount && (flags & VK_QUEUE_GRAPHICS_BIT) &&
            (flags & VK_QUEUE_TRANSFER_BIT)) {
            queueFamily = i;
            queueFound = true;
            break;
        }
    }
    if (!queueFound) return fail("graphicsTransferQueue", VK_ERROR_FEATURE_NOT_PRESENT);

    float priority = 1.0f;
    VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qci.queueFamilyIndex = queueFamily;
    qci.queueCount = 1;
    qci.pQueuePriorities = &priority;
    VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci.queueCreateInfoCount = 1;
    dci.pQueueCreateInfos = &qci;
    result = vkCreateDevice(physical, &dci, nullptr, &device);
    if (result != VK_SUCCESS) return fail("vkCreateDevice", result);
    vkGetDeviceQueue(device, queueFamily, 0, &queue);

    resources = std::make_unique<VulkanDeviceResourceManager>(physical, device, 256ULL * 1024ULL * 1024ULL);
    std::string managerError;
    if (!resources->initialize(managerError))
        return fail("deviceResourceManagerInitialize", VK_ERROR_INITIALIZATION_FAILED);

    // A live external owner lease must block device-manager reset.
    VkSamplerCreateInfo samplerInfo{VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};
    samplerInfo.magFilter = VK_FILTER_NEAREST;
    samplerInfo.minFilter = VK_FILTER_NEAREST;
    samplerInfo.mipmapMode = VK_SAMPLER_MIPMAP_MODE_NEAREST;
    samplerInfo.addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    samplerInfo.addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    samplerInfo.addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    samplerInfo.maxLod = 0.0f;
    result = vkCreateSampler(device, &samplerInfo, nullptr, &guardSampler);
    if (result != VK_SUCCESS) return fail("createResetGuardSampler", result);
    if (!resources->adoptSampler(guardSampler, guardLease, managerError))
        return fail("adoptResetGuardSampler", VK_ERROR_INITIALIZATION_FAILED);
    guardSampler = VK_NULL_HANDLE;
    const bool resetGuard =
        !resources->resetAfterDeviceIdle(managerError) &&
        managerError == "vulkanOwnedResourceLeasesStillOwned" && resources->initialized();
    guardLease.reset();
    if (!resetGuard) return fail("ownerLeaseResetGuard", VK_ERROR_INITIALIZATION_FAILED);
    ++checksPassed;

    VulkanResourceLease invalidView;
    const bool invalidHandleRejected =
        !resources->adoptImageView(VK_NULL_HANDLE, {}, invalidView, managerError) &&
        !invalidView && managerError == "vulkanImageViewHandleInvalid" && resources->initialized();
    if (!invalidHandleRejected)
        return fail("invalidHandleRejection", VK_ERROR_INITIALIZATION_FAILED);
    ++checksPassed;

    VkCommandPoolCreateInfo cpci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    cpci.queueFamilyIndex = queueFamily;
    result = vkCreateCommandPool(device, &cpci, nullptr, &commandPool);
    if (result != VK_SUCCESS) return fail("vkCreateCommandPool", result);

    VkFormatProperties fp{};
    vkGetPhysicalDeviceFormatProperties(physical, VK_FORMAT_R8G8B8A8_UNORM, &fp);
    const VkFormatFeatureFlags required =
        VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT;
    if ((fp.optimalTilingFeatures & required) != required)
        return fail("stressImageFormatFeatures", VK_ERROR_FORMAT_NOT_SUPPORTED);

    for (uint32_t cycle = 0; cycle < kCycles; ++cycle) {
        VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
        bci.size = kBufferBytes;
        bci.usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
        bci.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
        result = vkCreateBuffer(device, &bci, nullptr, &active.rawBuffer);
        if (result != VK_SUCCESS) return fail("vkCreateBuffer", result);
        VkMemoryRequirements breq{};
        vkGetBufferMemoryRequirements(device, active.rawBuffer, &breq);
        uint32_t btype = 0;
        if (!chooseStressMemoryType(memoryProperties, breq.memoryTypeBits,
                                    VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, btype))
            return fail("selectBufferMemoryType", VK_ERROR_FEATURE_NOT_PRESENT);
        VkMemoryAllocateInfo bai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
        bai.allocationSize = breq.size;
        bai.memoryTypeIndex = btype;
        result = vkAllocateMemory(device, &bai, nullptr, &active.rawBufferMemory);
        if (result != VK_SUCCESS) return fail("vkAllocateBufferMemory", result);
        result = vkBindBufferMemory(device, active.rawBuffer, active.rawBufferMemory, 0);
        if (result != VK_SUCCESS) return fail("vkBindBufferMemory", result);
        if (!resources->adoptBufferAllocation(active.rawBuffer, active.rawBufferMemory,
                                               active.buffer, managerError))
            return fail("adoptBufferAllocation", VK_ERROR_INITIALIZATION_FAILED);
        active.rawBuffer = VK_NULL_HANDLE;
        active.rawBufferMemory = VK_NULL_HANDLE;

        VkImageCreateInfo iciImage{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
        iciImage.imageType = VK_IMAGE_TYPE_2D;
        iciImage.format = VK_FORMAT_R8G8B8A8_UNORM;
        iciImage.extent = {kWidth, kHeight, 1};
        iciImage.mipLevels = 1;
        iciImage.arrayLayers = 1;
        iciImage.samples = VK_SAMPLE_COUNT_1_BIT;
        iciImage.tiling = VK_IMAGE_TILING_OPTIMAL;
        iciImage.usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_SAMPLED_BIT;
        iciImage.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
        iciImage.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
        result = vkCreateImage(device, &iciImage, nullptr, &active.rawImage);
        if (result != VK_SUCCESS) return fail("vkCreateStressImage", result);
        VkMemoryRequirements ireq{};
        vkGetImageMemoryRequirements(device, active.rawImage, &ireq);
        uint32_t itype = 0;
        if (!chooseStressMemoryType(memoryProperties, ireq.memoryTypeBits,
                                    VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, itype))
            return fail("selectImageMemoryType", VK_ERROR_FEATURE_NOT_PRESENT);
        VkMemoryAllocateInfo iai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
        iai.allocationSize = ireq.size;
        iai.memoryTypeIndex = itype;
        result = vkAllocateMemory(device, &iai, nullptr, &active.rawImageMemory);
        if (result != VK_SUCCESS) return fail("vkAllocateImageMemory", result);
        result = vkBindImageMemory(device, active.rawImage, active.rawImageMemory, 0);
        if (result != VK_SUCCESS) return fail("vkBindImageMemory", result);
        if (!resources->adoptImageAllocation(active.rawImage, active.rawImageMemory,
                                              active.image, managerError))
            return fail("adoptImageAllocation", VK_ERROR_INITIALIZATION_FAILED);
        active.rawImage = VK_NULL_HANDLE;
        active.rawImageMemory = VK_NULL_HANDLE;

        VkImageViewCreateInfo vci{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
        vci.image = active.image->handles().image;
        vci.viewType = VK_IMAGE_VIEW_TYPE_2D;
        vci.format = VK_FORMAT_R8G8B8A8_UNORM;
        vci.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
        result = vkCreateImageView(device, &vci, nullptr, &active.rawView);
        if (result != VK_SUCCESS) return fail("vkCreateImageView", result);
        if (!resources->adoptImageView(active.rawView, {active.image}, active.view, managerError))
            return fail("adoptImageView", VK_ERROR_INITIALIZATION_FAILED);
        active.rawView = VK_NULL_HANDLE;

        result = vkCreateSampler(device, &samplerInfo, nullptr, &active.rawSampler);
        if (result != VK_SUCCESS) return fail("vkCreateStressSampler", result);
        if (!resources->adoptSampler(active.rawSampler, active.sampler, managerError))
            return fail("adoptStressSampler", VK_ERROR_INITIALIZATION_FAILED);
        active.rawSampler = VK_NULL_HANDLE;

        VkAttachmentDescription attachment{};
        attachment.format = VK_FORMAT_R8G8B8A8_UNORM;
        attachment.samples = VK_SAMPLE_COUNT_1_BIT;
        attachment.loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR;
        attachment.storeOp = VK_ATTACHMENT_STORE_OP_STORE;
        attachment.stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE;
        attachment.stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE;
        attachment.initialLayout = VK_IMAGE_LAYOUT_GENERAL;
        attachment.finalLayout = VK_IMAGE_LAYOUT_GENERAL;
        VkAttachmentReference attachmentRef{};
        attachmentRef.attachment = 0;
        attachmentRef.layout = VK_IMAGE_LAYOUT_GENERAL;
        VkSubpassDescription subpass{};
        subpass.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS;
        subpass.colorAttachmentCount = 1;
        subpass.pColorAttachments = &attachmentRef;
        VkRenderPassCreateInfo rpci{VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO};
        rpci.attachmentCount = 1;
        rpci.pAttachments = &attachment;
        rpci.subpassCount = 1;
        rpci.pSubpasses = &subpass;
        result = vkCreateRenderPass(device, &rpci, nullptr, &active.rawRenderPass);
        if (result != VK_SUCCESS) return fail("vkCreateRenderPass", result);
        if (!resources->adoptRenderPass(active.rawRenderPass, active.renderPass, managerError))
            return fail("adoptRenderPass", VK_ERROR_INITIALIZATION_FAILED);
        active.rawRenderPass = VK_NULL_HANDLE;

        VkImageView attachmentView = active.view->handles().imageView;
        VkFramebufferCreateInfo fbci{VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};
        fbci.renderPass = active.renderPass->handles().renderPass;
        fbci.attachmentCount = 1;
        fbci.pAttachments = &attachmentView;
        fbci.width = kWidth;
        fbci.height = kHeight;
        fbci.layers = 1;
        result = vkCreateFramebuffer(device, &fbci, nullptr, &active.rawFramebuffer);
        if (result != VK_SUCCESS) return fail("vkCreateFramebuffer", result);
        if (!resources->adoptFramebuffer(active.rawFramebuffer,
                {active.view, active.renderPass}, active.framebuffer, managerError))
            return fail("adoptFramebuffer", VK_ERROR_INITIALIZATION_FAILED);
        active.rawFramebuffer = VK_NULL_HANDLE;

        VkDescriptorSetLayoutBinding binding{};
        binding.binding = 0;
        binding.descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
        binding.descriptorCount = 1;
        binding.stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
        VkDescriptorSetLayoutCreateInfo dlci{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
        dlci.bindingCount = 1;
        dlci.pBindings = &binding;
        result = vkCreateDescriptorSetLayout(device, &dlci, nullptr, &active.rawSetLayout);
        if (result != VK_SUCCESS) return fail("vkCreateDescriptorSetLayout", result);
        VkDescriptorPoolSize poolSize{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1};
        VkDescriptorPoolCreateInfo dpci{VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
        dpci.maxSets = 1;
        dpci.poolSizeCount = 1;
        dpci.pPoolSizes = &poolSize;
        result = vkCreateDescriptorPool(device, &dpci, nullptr, &active.rawDescriptorPool);
        if (result != VK_SUCCESS) return fail("vkCreateDescriptorPool", result);
        VkDescriptorSetAllocateInfo dsai{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};
        dsai.descriptorPool = active.rawDescriptorPool;
        dsai.descriptorSetCount = 1;
        dsai.pSetLayouts = &active.rawSetLayout;
        result = vkAllocateDescriptorSets(device, &dsai, &active.rawDescriptorSet);
        if (result != VK_SUCCESS) return fail("vkAllocateDescriptorSets", result);
        if (!resources->adoptDescriptorBundle(active.rawDescriptorPool, active.rawSetLayout,
                active.rawDescriptorSet, {active.view, active.sampler},
                active.descriptor, managerError))
            return fail("adoptDescriptorBundle", VK_ERROR_INITIALIZATION_FAILED);
        active.rawDescriptorPool = VK_NULL_HANDLE;
        active.rawSetLayout = VK_NULL_HANDLE;
        active.rawDescriptorSet = VK_NULL_HANDLE;

        VkDescriptorImageInfo imageDescriptor{};
        imageDescriptor.sampler = active.sampler->handles().sampler;
        imageDescriptor.imageView = active.view->handles().imageView;
        imageDescriptor.imageLayout = VK_IMAGE_LAYOUT_GENERAL;
        VkWriteDescriptorSet write{VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET};
        write.dstSet = active.descriptor->handles().descriptorSet;
        write.dstBinding = 0;
        write.descriptorCount = 1;
        write.descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
        write.pImageInfo = &imageDescriptor;
        vkUpdateDescriptorSets(device, 1, &write, 0, nullptr);

        // A lease from another manager must not be accepted, even on this VkDevice.
        if (cycle == 0) {
            foreignManager = std::make_unique<VulkanDeviceResourceManager>(physical, device);
            if (!foreignManager->initialize(managerError))
                return fail("foreignManagerInitialize", VK_ERROR_INITIALIZATION_FAILED);
            VulkanResourceLease foreignOutput;
            const bool rejected =
                !foreignManager->adoptImageView(active.view->handles().imageView,
                    {active.view}, foreignOutput, managerError) &&
                !foreignOutput && managerError == "vulkanResourceDependencyDeviceMismatch";
            std::string foreignResetError;
            const bool foreignReset = foreignManager->resetAfterDeviceIdle(foreignResetError);
            foreignManager.reset();
            if (!rejected || !foreignReset)
                return fail("crossManagerLeaseIsolation", VK_ERROR_INITIALIZATION_FAILED);
            ++checksPassed;
        }

        VkCommandBufferAllocateInfo cbai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
        cbai.commandPool = commandPool;
        cbai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
        cbai.commandBufferCount = 1;
        result = vkAllocateCommandBuffers(device, &cbai, &activeCommand);
        if (result != VK_SUCCESS) return fail("vkAllocateCommandBuffers", result);
        VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
        begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
        result = vkBeginCommandBuffer(activeCommand, &begin);
        if (result != VK_SUCCESS) return fail("vkBeginCommandBuffer", result);

        VkImageMemoryBarrier barrier{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
        barrier.srcAccessMask = 0;
        barrier.dstAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;
        barrier.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
        barrier.newLayout = VK_IMAGE_LAYOUT_GENERAL;
        barrier.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        barrier.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        barrier.image = active.image->handles().image;
        barrier.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
        vkCmdPipelineBarrier(activeCommand, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
            VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, 0,
            0, nullptr, 0, nullptr, 1, &barrier);

        VkClearValue clear{};
        clear.color.float32[0] = 0.125f;
        clear.color.float32[1] = 0.25f;
        clear.color.float32[2] = 0.5f;
        clear.color.float32[3] = 1.0f;
        VkRenderPassBeginInfo rpBegin{VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};
        rpBegin.renderPass = active.renderPass->handles().renderPass;
        rpBegin.framebuffer = active.framebuffer->handles().framebuffer;
        rpBegin.renderArea.extent = {kWidth, kHeight};
        rpBegin.clearValueCount = 1;
        rpBegin.pClearValues = &clear;
        vkCmdBeginRenderPass(activeCommand, &rpBegin, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdEndRenderPass(activeCommand);
        vkCmdFillBuffer(activeCommand, active.buffer->handles().buffer, 0, kBufferBytes,
                        0x91E00000u + cycle);
        result = vkEndCommandBuffer(activeCommand);
        if (result != VK_SUCCESS) return fail("vkEndCommandBuffer", result);

        VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        result = vkCreateFence(device, &fci, nullptr, &activeFence);
        if (result != VK_SUCCESS) return fail("vkCreateFence", result);
        VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
        submit.commandBufferCount = 1;
        submit.pCommandBuffers = &activeCommand;
        result = vkQueueSubmit(queue, 1, &submit, activeFence);
        if (result != VK_SUCCESS) return fail("vkQueueSubmit", result);

        const uint64_t serial = static_cast<uint64_t>(cycle) + 1;
        if (!resources->markResourceSubmissionUsed(serial,
                {active.buffer, active.framebuffer, active.descriptor}, managerError))
            return fail("markResourceSubmissionUsed", VK_ERROR_INITIALIZATION_FAILED);
        if (resources->lastSubmittedSerial() != serial)
            return fail("submissionSerialTracking", VK_ERROR_INITIALIZATION_FAILED);
        ++checksPassed;

        WeakStressResources weak(active);
        releaseStressLeases(active);
        if (!weak.allAlive())
            return fail("inFlightLeaseRetention", VK_ERROR_INITIALIZATION_FAILED);
        ++checksPassed;

        result = vkWaitForFences(device, 1, &activeFence, VK_TRUE, 10000000000ULL);
        if (result != VK_SUCCESS) return fail("vkWaitForFences", result);
        if (!resources->collectCompletedSubmission(serial, managerError) ||
            resources->completedSerial() != serial)
            return fail("collectCompletedSubmission", VK_ERROR_INITIALIZATION_FAILED);
        ++checksPassed;

        if (!weak.allExpired())
            return fail("resourceDependencyReleaseAfterFence", VK_ERROR_INITIALIZATION_FAILED);
        ++checksPassed;
        ++cyclesCompleted;

        vkDestroyFence(device, activeFence, nullptr);
        activeFence = VK_NULL_HANDLE;
        vkFreeCommandBuffers(device, commandPool, 1, &activeCommand);
        activeCommand = VK_NULL_HANDLE;
    }

    PeanutsVulkanResourceRegistryStats registryStats{};
    if (!resources->resourceRegistryStats(registryStats) ||
        registryStats.active_resources != 0)
        return fail("resourceRegistryAllCyclesRetired", VK_ERROR_INITIALIZATION_FAILED);
    ++checksPassed;

    if (!resources->resetAfterDeviceIdle(managerError))
        return fail("finalDeviceResourceReset", VK_ERROR_INITIALIZATION_FAILED);

    std::ostringstream report;
    report << "{\"ok\":true,\"stage\":\"complete\""
           << ",\"cyclesRequested\":" << kCycles
           << ",\"cyclesCompleted\":" << cyclesCompleted
           << ",\"checksRequested\":" << kChecksRequested
           << ",\"checksPassed\":" << checksPassed
           << ",\"resourceKindsExercised\":7"
           << ",\"queueSubmissions\":" << cyclesCompleted
           << ",\"ownerLeaseResetGuard\":true"
           << ",\"invalidHandleRejected\":true"
           << ",\"crossManagerLeaseRejected\":true"
           << ",\"submissionSerialsMonotonic\":true"
           << ",\"allResourceGroupsRetainedBeforeFenceCollection\":true"
           << ",\"dependencyGraphReleasedAfterFenceCollection\":true"
           << ",\"resourceRegistryEmptyAfterRetirement\":true"
           << ",\"resourceRegistryAllocatedSlots\":" << registryStats.allocated_slots
           << ",\"renderPassClears\":" << cyclesCompleted
           << ",\"bufferFillCommands\":" << cyclesCompleted
           << ",\"allocationBytesPerCycleUpperBound\":"
           << (kBufferBytes + kWidth * kHeight * 4)
           << ",\"outOfMemoryFaultInjection\":false"
           << ",\"fence\":\"VK_SUCCESS\"}";
    const std::string json = report.str();
    cleanup();
    return env->NewStringUTF(json.c_str());
}
