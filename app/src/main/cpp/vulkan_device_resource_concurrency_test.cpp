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

struct Slot {
    VulkanResourceLease buffer, image, view, sampler, renderPass, framebuffer, descriptor;
    VkBuffer rawBuffer = VK_NULL_HANDLE;
    VkDeviceMemory rawBufferMemory = VK_NULL_HANDLE;
    VkImage rawImage = VK_NULL_HANDLE;
    VkDeviceMemory rawImageMemory = VK_NULL_HANDLE;
    VkImageView rawView = VK_NULL_HANDLE;
    VkSampler rawSampler = VK_NULL_HANDLE;
    VkRenderPass rawRenderPass = VK_NULL_HANDLE;
    VkFramebuffer rawFramebuffer = VK_NULL_HANDLE;
    VkDescriptorSetLayout rawLayout = VK_NULL_HANDLE;
    VkDescriptorPool rawPool = VK_NULL_HANDLE;
    VkDescriptorSet rawSet = VK_NULL_HANDLE;
};

using WeakSet = std::array<std::weak_ptr<VulkanResourceObject>, 7>;

WeakSet weaken(const Slot& s) {
    return {s.buffer, s.image, s.view, s.sampler, s.renderPass, s.framebuffer, s.descriptor};
}

bool weakAlive(const WeakSet& s) {
    for (const auto& item : s) if (item.expired()) return false;
    return true;
}

bool weakExpired(const WeakSet& s) {
    for (const auto& item : s) if (!item.expired()) return false;
    return true;
}

void releaseSlot(Slot& s) {
    // Release dependants before their retained dependencies.
    s.descriptor.reset();
    s.framebuffer.reset();
    s.view.reset();
    s.sampler.reset();
    s.renderPass.reset();
    s.image.reset();
    s.buffer.reset();
}

void cleanupSlot(VkDevice device, Slot& s) {
    releaseSlot(s);
    if (!device) return;
    if (s.rawFramebuffer) vkDestroyFramebuffer(device, s.rawFramebuffer, nullptr);
    if (s.rawPool) vkDestroyDescriptorPool(device, s.rawPool, nullptr);
    if (s.rawLayout) vkDestroyDescriptorSetLayout(device, s.rawLayout, nullptr);
    if (s.rawSampler) vkDestroySampler(device, s.rawSampler, nullptr);
    if (s.rawView) vkDestroyImageView(device, s.rawView, nullptr);
    if (s.rawRenderPass) vkDestroyRenderPass(device, s.rawRenderPass, nullptr);
    if (s.rawImage) vkDestroyImage(device, s.rawImage, nullptr);
    if (s.rawImageMemory) vkFreeMemory(device, s.rawImageMemory, nullptr);
    if (s.rawBuffer) vkDestroyBuffer(device, s.rawBuffer, nullptr);
    if (s.rawBufferMemory) vkFreeMemory(device, s.rawBufferMemory, nullptr);
    s = {};
}

bool chooseMemory(const VkPhysicalDeviceMemoryProperties& p, uint32_t bits,
                  VkMemoryPropertyFlags preferred, uint32_t& selected) {
    int fallback = -1;
    for (uint32_t i = 0; i < p.memoryTypeCount; ++i) {
        if ((bits & (1u << i)) == 0) continue;
        if ((p.memoryTypes[i].propertyFlags & preferred) == preferred) {
            selected = i;
            return true;
        }
        if (fallback < 0) fallback = static_cast<int>(i);
    }
    if (fallback < 0) return false;
    selected = static_cast<uint32_t>(fallback);
    return true;
}

bool checkpoint(const VulkanResourceLease& lease, uint32_t failAfter,
                uint32_t& adopted, bool& injected,
                std::vector<std::weak_ptr<VulkanResourceObject>>& weak,
                std::string& error) {
    ++adopted;
    weak.emplace_back(lease);
    if (failAfter != 0 && adopted == failAfter) {
        injected = true;
        error = "injectedPartialConstructionFailure";
        return false;
    }
    return true;
}

bool createSlot(VkDevice device, const VkPhysicalDeviceMemoryProperties& memoryProperties,
                VulkanDeviceResourceManager& manager, Slot& s,
                uint32_t failAfter, bool& injected,
                std::vector<std::weak_ptr<VulkanResourceObject>>& weak,
                std::string& error, VkResult& failure) {
    injected = false;
    error.clear();
    failure = VK_SUCCESS;
    uint32_t adopted = 0;
    auto vkFail = [&](const char* stage, VkResult result) {
        error = stage;
        failure = result;
        return false;
    };

    VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
    bci.size = 256;
    bci.usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    bci.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    VkResult r = vkCreateBuffer(device, &bci, nullptr, &s.rawBuffer);
    if (r != VK_SUCCESS) return vkFail("vkCreateBuffer", r);
    VkMemoryRequirements breq{};
    vkGetBufferMemoryRequirements(device, s.rawBuffer, &breq);
    uint32_t btype = 0;
    if (!chooseMemory(memoryProperties, breq.memoryTypeBits,
                      VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, btype))
        return vkFail("bufferMemoryType", VK_ERROR_FEATURE_NOT_PRESENT);
    VkMemoryAllocateInfo bai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    bai.allocationSize = breq.size;
    bai.memoryTypeIndex = btype;
    r = vkAllocateMemory(device, &bai, nullptr, &s.rawBufferMemory);
    if (r != VK_SUCCESS) return vkFail("vkAllocateBufferMemory", r);
    r = vkBindBufferMemory(device, s.rawBuffer, s.rawBufferMemory, 0);
    if (r != VK_SUCCESS) return vkFail("vkBindBufferMemory", r);
    if (!manager.adoptBufferAllocation(s.rawBuffer, s.rawBufferMemory, s.buffer, error))
        return vkFail("adoptBufferAllocation", VK_ERROR_INITIALIZATION_FAILED);
    s.rawBuffer = VK_NULL_HANDLE;
    s.rawBufferMemory = VK_NULL_HANDLE;
    if (!checkpoint(s.buffer, failAfter, adopted, injected, weak, error)) return false;

    VkImageCreateInfo ici{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
    ici.imageType = VK_IMAGE_TYPE_2D;
    ici.format = VK_FORMAT_R8G8B8A8_UNORM;
    ici.extent = {8, 8, 1};
    ici.mipLevels = 1;
    ici.arrayLayers = 1;
    ici.samples = VK_SAMPLE_COUNT_1_BIT;
    ici.tiling = VK_IMAGE_TILING_OPTIMAL;
    ici.usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_SAMPLED_BIT;
    ici.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    ici.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    r = vkCreateImage(device, &ici, nullptr, &s.rawImage);
    if (r != VK_SUCCESS) return vkFail("vkCreateImage", r);
    VkMemoryRequirements ireq{};
    vkGetImageMemoryRequirements(device, s.rawImage, &ireq);
    uint32_t itype = 0;
    if (!chooseMemory(memoryProperties, ireq.memoryTypeBits,
                      VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, itype))
        return vkFail("imageMemoryType", VK_ERROR_FEATURE_NOT_PRESENT);
    VkMemoryAllocateInfo iai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    iai.allocationSize = ireq.size;
    iai.memoryTypeIndex = itype;
    r = vkAllocateMemory(device, &iai, nullptr, &s.rawImageMemory);
    if (r != VK_SUCCESS) return vkFail("vkAllocateImageMemory", r);
    r = vkBindImageMemory(device, s.rawImage, s.rawImageMemory, 0);
    if (r != VK_SUCCESS) return vkFail("vkBindImageMemory", r);
    if (!manager.adoptImageAllocation(s.rawImage, s.rawImageMemory, s.image, error))
        return vkFail("adoptImageAllocation", VK_ERROR_INITIALIZATION_FAILED);
    s.rawImage = VK_NULL_HANDLE;
    s.rawImageMemory = VK_NULL_HANDLE;
    if (!checkpoint(s.image, failAfter, adopted, injected, weak, error)) return false;

    VkImageViewCreateInfo vci{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
    vci.image = s.image->handles().image;
    vci.viewType = VK_IMAGE_VIEW_TYPE_2D;
    vci.format = VK_FORMAT_R8G8B8A8_UNORM;
    vci.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    r = vkCreateImageView(device, &vci, nullptr, &s.rawView);
    if (r != VK_SUCCESS) return vkFail("vkCreateImageView", r);
    if (!manager.adoptImageView(s.rawView, {s.image}, s.view, error))
        return vkFail("adoptImageView", VK_ERROR_INITIALIZATION_FAILED);
    s.rawView = VK_NULL_HANDLE;
    if (!checkpoint(s.view, failAfter, adopted, injected, weak, error)) return false;

    VkSamplerCreateInfo sci{VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};
    sci.magFilter = VK_FILTER_NEAREST;
    sci.minFilter = VK_FILTER_NEAREST;
    sci.mipmapMode = VK_SAMPLER_MIPMAP_MODE_NEAREST;
    sci.addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    sci.addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    sci.addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    sci.maxLod = 0.0f;
    r = vkCreateSampler(device, &sci, nullptr, &s.rawSampler);
    if (r != VK_SUCCESS) return vkFail("vkCreateSampler", r);
    if (!manager.adoptSampler(s.rawSampler, s.sampler, error))
        return vkFail("adoptSampler", VK_ERROR_INITIALIZATION_FAILED);
    s.rawSampler = VK_NULL_HANDLE;
    if (!checkpoint(s.sampler, failAfter, adopted, injected, weak, error)) return false;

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
    r = vkCreateRenderPass(device, &rpci, nullptr, &s.rawRenderPass);
    if (r != VK_SUCCESS) return vkFail("vkCreateRenderPass", r);
    if (!manager.adoptRenderPass(s.rawRenderPass, s.renderPass, error))
        return vkFail("adoptRenderPass", VK_ERROR_INITIALIZATION_FAILED);
    s.rawRenderPass = VK_NULL_HANDLE;
    if (!checkpoint(s.renderPass, failAfter, adopted, injected, weak, error)) return false;

    VkImageView attachmentView = s.view->handles().imageView;
    VkFramebufferCreateInfo fbci{VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};
    fbci.renderPass = s.renderPass->handles().renderPass;
    fbci.attachmentCount = 1;
    fbci.pAttachments = &attachmentView;
    fbci.width = 8;
    fbci.height = 8;
    fbci.layers = 1;
    r = vkCreateFramebuffer(device, &fbci, nullptr, &s.rawFramebuffer);
    if (r != VK_SUCCESS) return vkFail("vkCreateFramebuffer", r);
    if (!manager.adoptFramebuffer(s.rawFramebuffer, {s.view, s.renderPass}, s.framebuffer, error))
        return vkFail("adoptFramebuffer", VK_ERROR_INITIALIZATION_FAILED);
    s.rawFramebuffer = VK_NULL_HANDLE;
    if (!checkpoint(s.framebuffer, failAfter, adopted, injected, weak, error)) return false;

    VkDescriptorSetLayoutBinding binding{};
    binding.binding = 0;
    binding.descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    binding.descriptorCount = 1;
    binding.stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT;
    VkDescriptorSetLayoutCreateInfo dlci{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
    dlci.bindingCount = 1;
    dlci.pBindings = &binding;
    r = vkCreateDescriptorSetLayout(device, &dlci, nullptr, &s.rawLayout);
    if (r != VK_SUCCESS) return vkFail("vkCreateDescriptorSetLayout", r);
    VkDescriptorPoolSize poolSize{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1};
    VkDescriptorPoolCreateInfo dpci{VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
    dpci.maxSets = 1;
    dpci.poolSizeCount = 1;
    dpci.pPoolSizes = &poolSize;
    r = vkCreateDescriptorPool(device, &dpci, nullptr, &s.rawPool);
    if (r != VK_SUCCESS) return vkFail("vkCreateDescriptorPool", r);
    VkDescriptorSetAllocateInfo dsai{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};
    dsai.descriptorPool = s.rawPool;
    dsai.descriptorSetCount = 1;
    dsai.pSetLayouts = &s.rawLayout;
    r = vkAllocateDescriptorSets(device, &dsai, &s.rawSet);
    if (r != VK_SUCCESS) return vkFail("vkAllocateDescriptorSets", r);
    if (!manager.adoptDescriptorBundle(s.rawPool, s.rawLayout, s.rawSet,
            {s.view, s.sampler}, s.descriptor, error))
        return vkFail("adoptDescriptorBundle", VK_ERROR_INITIALIZATION_FAILED);
    s.rawPool = VK_NULL_HANDLE;
    s.rawLayout = VK_NULL_HANDLE;
    s.rawSet = VK_NULL_HANDLE;
    if (!checkpoint(s.descriptor, failAfter, adopted, injected, weak, error)) return false;

    VkDescriptorImageInfo imageInfo{};
    imageInfo.sampler = s.sampler->handles().sampler;
    imageInfo.imageView = s.view->handles().imageView;
    imageInfo.imageLayout = VK_IMAGE_LAYOUT_GENERAL;
    VkWriteDescriptorSet write{VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET};
    write.dstSet = s.descriptor->handles().descriptorSet;
    write.dstBinding = 0;
    write.descriptorCount = 1;
    write.descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    write.pImageInfo = &imageInfo;
    vkUpdateDescriptorSets(device, 1, &write, 0, nullptr);
    return true;
}

bool recordSlot(VkDevice device, VkCommandPool pool, const Slot& s,
                bool graphicsWork, VkCommandBuffer& command, VkResult& failure) {
    VkCommandBufferAllocateInfo cbai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    cbai.commandPool = pool;
    cbai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cbai.commandBufferCount = 1;
    VkResult r = vkAllocateCommandBuffers(device, &cbai, &command);
    if (r != VK_SUCCESS) { failure = r; return false; }
    VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    r = vkBeginCommandBuffer(command, &begin);
    if (r != VK_SUCCESS) { failure = r; return false; }

    if (graphicsWork) {
        VkImageMemoryBarrier barrier{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
        barrier.srcAccessMask = 0;
        barrier.dstAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;
        barrier.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
        barrier.newLayout = VK_IMAGE_LAYOUT_GENERAL;
        barrier.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        barrier.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        barrier.image = s.image->handles().image;
        barrier.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
        vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
            VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, 0,
            0, nullptr, 0, nullptr, 1, &barrier);
        VkClearValue clear{};
        clear.color.float32[0] = 0.125f;
        clear.color.float32[1] = 0.25f;
        clear.color.float32[2] = 0.5f;
        clear.color.float32[3] = 1.0f;
        VkRenderPassBeginInfo rpBegin{VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};
        rpBegin.renderPass = s.renderPass->handles().renderPass;
        rpBegin.framebuffer = s.framebuffer->handles().framebuffer;
        rpBegin.renderArea.extent = {8, 8};
        rpBegin.clearValueCount = 1;
        rpBegin.pClearValues = &clear;
        vkCmdBeginRenderPass(command, &rpBegin, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdEndRenderPass(command);
    }
    vkCmdFillBuffer(command, s.buffer->handles().buffer, 0, 256, 0x91F00000u);
    r = vkEndCommandBuffer(command);
    if (r != VK_SUCCESS) { failure = r; return false; }
    failure = VK_SUCCESS;
    return true;
}
} // namespace

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runConcurrentResourceLifetimeStressTest(
    JNIEnv* env, jobject) {
    constexpr uint32_t kPartialStages = 7;
    constexpr uint32_t kSubmissionCount = 3;
    uint32_t checksPassed = 0, checksRequested = 0, cyclesCompleted = 0;

    VkInstance instance = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    VkQueue graphicsQueue = VK_NULL_HANDLE, transferQueue = VK_NULL_HANDLE;
    VkCommandPool graphicsPool = VK_NULL_HANDLE, transferPool = VK_NULL_HANDLE;
    VkSemaphore gateSemaphore = VK_NULL_HANDLE;
    VkFence fences[kSubmissionCount + 1]{};
    VkCommandBuffer commands[kSubmissionCount]{};
    VkPhysicalDeviceMemoryProperties memoryProperties{};
    std::unique_ptr<VulkanDeviceResourceManager> manager;
    std::array<Slot, kSubmissionCount> slots{};
    std::array<WeakSet, kSubmissionCount> weakSets{};
    Slot reuseSlot;
    VulkanResourceLease teardownGuard;
    VkSampler rawTeardownSampler = VK_NULL_HANDLE;
    bool independentQueue = false;
    uint32_t graphicsFamily = 0, transferFamily = 0, transferQueueIndex = 0;

    auto cleanup = [&]() {
        if (device) (void)vkDeviceWaitIdle(device);
        for (auto& slot : slots) cleanupSlot(device, slot);
        cleanupSlot(device, reuseSlot);
        teardownGuard.reset();
        if (rawTeardownSampler && device) vkDestroySampler(device, rawTeardownSampler, nullptr);
        rawTeardownSampler = VK_NULL_HANDLE;
        if (manager) {
            std::string ignored;
            (void)manager->resetAfterDeviceIdle(ignored);
            manager.reset();
        }
        if (device) {
            for (auto& fence : fences) if (fence) vkDestroyFence(device, fence, nullptr);
            if (gateSemaphore) vkDestroySemaphore(device, gateSemaphore, nullptr);
            if (graphicsPool) vkDestroyCommandPool(device, graphicsPool, nullptr);
            if (transferPool && transferPool != graphicsPool)
                vkDestroyCommandPool(device, transferPool, nullptr);
            vkDestroyDevice(device, nullptr);
        }
        if (instance) vkDestroyInstance(instance, nullptr);
        device = VK_NULL_HANDLE;
        instance = VK_NULL_HANDLE;
    };

    auto fail = [&](const char* stage, VkResult result) -> jstring {
        std::ostringstream out;
        out << "{\"ok\":false,\"stage\":\"" << stage
            << "\",\"vkResult\":" << static_cast<int32_t>(result)
            << ",\"cyclesCompleted\":" << cyclesCompleted
            << ",\"cyclesRequested\":3,\"checksPassed\":" << checksPassed
            << ",\"checksRequested\":" << checksRequested
            << ",\"independentQueueCompletion\":" << (independentQueue ? "true" : "false") << "}";
        const std::string json = out.str();
        cleanup();
        return env->NewStringUTF(json.c_str());
    };

    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "Peanuts Concurrent Vulkan Resource Lifetime Stress";
    app.apiVersion = VK_API_VERSION_1_0;
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    VkResult r = vkCreateInstance(&ici, nullptr, &instance);
    if (r != VK_SUCCESS) return fail("vkCreateInstance", r);

    uint32_t physicalCount = 0;
    r = vkEnumeratePhysicalDevices(instance, &physicalCount, nullptr);
    if (r != VK_SUCCESS || physicalCount == 0)
        return fail("vkEnumeratePhysicalDevices", r == VK_SUCCESS ? VK_ERROR_INITIALIZATION_FAILED : r);
    std::vector<VkPhysicalDevice> physicalDevices(physicalCount);
    r = vkEnumeratePhysicalDevices(instance, &physicalCount, physicalDevices.data());
    if (r != VK_SUCCESS) return fail("vkEnumeratePhysicalDevices", r);
    physical = physicalDevices.front();
    vkGetPhysicalDeviceMemoryProperties(physical, &memoryProperties);

    uint32_t familyCount = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, nullptr);
    std::vector<VkQueueFamilyProperties> families(familyCount);
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &familyCount, families.data());
    bool graphicsFound = false;
    for (uint32_t i = 0; i < familyCount; ++i) {
        if (families[i].queueCount && (families[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) &&
            (families[i].queueFlags & VK_QUEUE_TRANSFER_BIT)) {
            graphicsFamily = i;
            graphicsFound = true;
            break;
        }
    }
    if (!graphicsFound) return fail("graphicsQueueFamily", VK_ERROR_FEATURE_NOT_PRESENT);

    if (families[graphicsFamily].queueCount >= 2) {
        independentQueue = true;
        transferFamily = graphicsFamily;
        transferQueueIndex = 1;
    } else {
        for (uint32_t i = 0; i < familyCount; ++i) {
            if (i != graphicsFamily && families[i].queueCount &&
                (families[i].queueFlags & VK_QUEUE_TRANSFER_BIT)) {
                independentQueue = true;
                transferFamily = i;
                transferQueueIndex = 0;
                break;
            }
        }
    }
    if (!independentQueue) {
        transferFamily = graphicsFamily;
        transferQueueIndex = 0;
    }

    float priorities[2] = {1.0f, 1.0f};
    VkDeviceQueueCreateInfo queueInfos[2]{};
    queueInfos[0] = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    queueInfos[0].queueFamilyIndex = graphicsFamily;
    queueInfos[0].queueCount = independentQueue && transferFamily == graphicsFamily ? 2u : 1u;
    queueInfos[0].pQueuePriorities = priorities;
    uint32_t queueInfoCount = 1;
    if (independentQueue && transferFamily != graphicsFamily) {
        queueInfos[1] = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
        queueInfos[1].queueFamilyIndex = transferFamily;
        queueInfos[1].queueCount = 1;
        queueInfos[1].pQueuePriorities = priorities;
        queueInfoCount = 2;
    }
    VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci.queueCreateInfoCount = queueInfoCount;
    dci.pQueueCreateInfos = queueInfos;
    r = vkCreateDevice(physical, &dci, nullptr, &device);
    if (r != VK_SUCCESS) return fail("vkCreateDevice", r);
    vkGetDeviceQueue(device, graphicsFamily, 0, &graphicsQueue);
    vkGetDeviceQueue(device, transferFamily, transferQueueIndex, &transferQueue);

    manager = std::make_unique<VulkanDeviceResourceManager>(physical, device, 128ULL * 1024ULL * 1024ULL);
    std::string managerError;
    if (!manager->initialize(managerError))
        return fail("resourceManagerInitialize", VK_ERROR_INITIALIZATION_FAILED);

    // Device idle cannot retire a host-side reservation that has not yet
    // reached vkQueueSubmit. Reset must reject it and leave the manager live.
    constexpr uint64_t kPreparedResetGuardSerial = 100;
    if (!manager->prepareResourceSubmission(kPreparedResetGuardSerial, {}, managerError))
        return fail("prepareResetGuardSubmission", VK_ERROR_INITIALIZATION_FAILED);
    const bool preparedResetRejected =
        !manager->resetAfterDeviceIdle(managerError) &&
        managerError == "vulkanPreparedResourceSubmissionsStillOwned" &&
        manager->initialized() && manager->lastSubmittedSerial() == 0 &&
        manager->completedSerial() == 0;
    ++checksRequested;
    if (preparedResetRejected) ++checksPassed;
    else return fail("resetRejectedPreparedSubmission", VK_ERROR_INITIALIZATION_FAILED);
    if (!manager->cancelPreparedResourceSubmission(kPreparedResetGuardSerial, managerError))
        return fail("cancelResetGuardSubmission", VK_ERROR_INITIALIZATION_FAILED);
    ++checksRequested;
    if (manager->initialized() && manager->lastSubmittedSerial() == 0 &&
        manager->completedSerial() == 0) ++checksPassed;
    else return fail("preparedResetGuardCancellation", VK_ERROR_INITIALIZATION_FAILED);

    // Seven deterministic construction failures, one after each ownership adoption.
    for (uint32_t stage = 1; stage <= kPartialStages; ++stage) {
        Slot partial;
        bool injected = false;
        std::vector<std::weak_ptr<VulkanResourceObject>> weak;
        std::string error;
        VkResult failure = VK_SUCCESS;
        const bool completed = createSlot(device, memoryProperties, *manager,
                                          partial, stage, injected, weak, error, failure);
        const bool expected = !completed && injected &&
            error == "injectedPartialConstructionFailure";
        cleanupSlot(device, partial);
        bool expired = true;
        for (const auto& item : weak) if (!item.expired()) expired = false;
        ++checksRequested;
        if (expected && expired && manager->initialized()) ++checksPassed;
        else return fail("partialConstructionRollback", failure);
    }

    VkFormatProperties fp{};
    vkGetPhysicalDeviceFormatProperties(physical, VK_FORMAT_R8G8B8A8_UNORM, &fp);
    const VkFormatFeatureFlags needed =
        VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT;
    if ((fp.optimalTilingFeatures & needed) != needed)
        return fail("stressImageFormatFeatures", VK_ERROR_FORMAT_NOT_SUPPORTED);

    for (uint32_t i = 0; i < kSubmissionCount; ++i) {
        bool injected = false;
        std::vector<std::weak_ptr<VulkanResourceObject>> weak;
        std::string error;
        VkResult failure = VK_SUCCESS;
        if (!createSlot(device, memoryProperties, *manager,
                        slots[i], 0, injected, weak, error, failure))
            return fail("createSubmissionResourceSet", failure);
        weakSets[i] = weaken(slots[i]);
    }

    VkCommandPoolCreateInfo graphicsPoolInfo{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    graphicsPoolInfo.queueFamilyIndex = graphicsFamily;
    r = vkCreateCommandPool(device, &graphicsPoolInfo, nullptr, &graphicsPool);
    if (r != VK_SUCCESS) return fail("createGraphicsCommandPool", r);
    if (transferFamily == graphicsFamily) {
        transferPool = graphicsPool;
    } else {
        VkCommandPoolCreateInfo transferPoolInfo{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
        transferPoolInfo.queueFamilyIndex = transferFamily;
        r = vkCreateCommandPool(device, &transferPoolInfo, nullptr, &transferPool);
        if (r != VK_SUCCESS) return fail("createTransferCommandPool", r);
    }

    // The semaphore signal is submitted before its wait operation. This is
    // required for binary semaphores by Vulkan; wait-before-signal is not valid.
    VkSemaphoreCreateInfo sci{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    r = vkCreateSemaphore(device, &sci, nullptr, &gateSemaphore);
    if (r != VK_SUCCESS) return fail("createQueueGateSemaphore", r);

    for (uint32_t i = 0; i < kSubmissionCount; ++i) {
        const bool graphicsWork = (i == 0);
        const VkCommandPool pool = (i == 0) ? graphicsPool : transferPool;
        if (!recordSlot(device, pool, slots[i], graphicsWork, commands[i], r))
            return fail("recordConcurrentSubmission", r);
        VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        r = vkCreateFence(device, &fci, nullptr, &fences[i]);
        if (r != VK_SUCCESS) return fail("createSubmissionFence", r);
    }

    // Queue the two fast transfer submissions first. They use logical serials
    // 2 and 3 so completion can be recorded out of order while serial 1 remains
    // a gap in the contiguous watermark.
    for (uint32_t i = 1; i < kSubmissionCount; ++i) {
        VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
        submit.commandBufferCount = 1;
        submit.pCommandBuffers = &commands[i];
        r = vkQueueSubmit(transferQueue, 1, &submit, fences[i]);
        if (r != VK_SUCCESS) return fail(i == 1 ? "vkQueueSubmit_serial2" : "vkQueueSubmit_serial3", r);
        const uint64_t serial = static_cast<uint64_t>(i) + 1;
        const std::vector<VulkanResourceLease> uses = {
            slots[i].buffer, slots[i].image, slots[i].view, slots[i].sampler,
            slots[i].renderPass, slots[i].framebuffer, slots[i].descriptor
        };
        if (!manager->markResourceSubmissionUsed(serial, uses, managerError))
            return fail("markResourceSubmissionUsed_serial2or3", VK_ERROR_INITIALIZATION_FAILED);
        ++checksRequested;
        if (manager->lastSubmittedSerial() == serial) ++checksPassed;
        else return fail("submissionSerialTracking", VK_ERROR_INITIALIZATION_FAILED);
    }

    // Signal after serials 2 and 3 on the transfer queue, then submit serial 1
    // as a waiter. The signal operation is therefore already pending when the
    // binary wait is submitted, and serial 1 cannot execute ahead of 2 and 3.
    VkSubmitInfo signalGate{VK_STRUCTURE_TYPE_SUBMIT_INFO};
    signalGate.signalSemaphoreCount = 1;
    signalGate.pSignalSemaphores = &gateSemaphore;
    r = vkQueueSubmit(transferQueue, 1, &signalGate, VK_NULL_HANDLE);
    if (r != VK_SUCCESS) return fail("vkQueueSubmit_gateSignal", r);

    VkSubmitInfo serial1Submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
    serial1Submit.waitSemaphoreCount = 1;
    serial1Submit.pWaitSemaphores = &gateSemaphore;
    VkPipelineStageFlags waitStage = VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT;
    serial1Submit.pWaitDstStageMask = &waitStage;
    serial1Submit.commandBufferCount = 1;
    serial1Submit.pCommandBuffers = &commands[0];
    r = vkQueueSubmit(graphicsQueue, 1, &serial1Submit, fences[0]);
    if (r != VK_SUCCESS) return fail("vkQueueSubmit_serial1", r);
    std::vector<VulkanResourceLease> serial1Uses = {
        slots[0].buffer, slots[0].image, slots[0].view, slots[0].sampler,
        slots[0].renderPass, slots[0].framebuffer, slots[0].descriptor
    };
    if (!manager->markResourceSubmissionUsed(1, serial1Uses, managerError))
        return fail("markResourceSubmissionUsed_serial1", VK_ERROR_INITIALIZATION_FAILED);
    // Drop the test's temporary owner references. From this point the manager's
    // submission record must be the only owner keeping serial 1 resources alive.
    serial1Uses.clear();
    ++checksRequested;
    if (manager->lastSubmittedSerial() == 3) ++checksPassed;
    else return fail("submissionSerialTrackingOutOfOrder", VK_ERROR_INITIALIZATION_FAILED);

    for (auto& slot : slots) releaseSlot(slot);
    ++checksRequested;
    bool allRetained = true;
    for (const auto& weak : weakSets) if (!weakAlive(weak)) allRetained = false;
    if (allRetained) ++checksPassed;
    else return fail("multiSubmissionRetention", VK_ERROR_INITIALIZATION_FAILED);

    // The transfer queue processes serials 2 and 3 before its gate signal;
    // serial 1 is submitted only after that signal has been queued.
    r = vkWaitForFences(device, 1, &fences[2], VK_TRUE, 10000000000ULL);
    if (r != VK_SUCCESS) return fail("waitSerial3Fence", r);

    if (!manager->collectCompletedSubmission(3, managerError))
        return fail("collectSerial3OutOfOrder", VK_ERROR_INITIALIZATION_FAILED);
    ++checksRequested;
    if (weakExpired(weakSets[2]) && !weakExpired(weakSets[0]) &&
        manager->completedSerial() == 0) ++checksPassed;
    else return fail("serial3ExactRetirement", VK_ERROR_INITIALIZATION_FAILED);

    if (!manager->collectCompletedSubmission(2, managerError))
        return fail("collectSerial2OutOfOrder", VK_ERROR_INITIALIZATION_FAILED);
    ++checksRequested;
    if (weakExpired(weakSets[1]) && !weakExpired(weakSets[0]) &&
        manager->completedSerial() == 0) ++checksPassed;
    else return fail("serial2ExactRetirement", VK_ERROR_INITIALIZATION_FAILED);

    r = vkWaitForFences(device, 1, &fences[0], VK_TRUE, 10000000000ULL);
    if (r != VK_SUCCESS) return fail("waitSerial1Fence", r);
    if (!manager->collectCompletedSubmission(1, managerError))
        return fail("collectSerial1AfterGap", VK_ERROR_INITIALIZATION_FAILED);
    ++checksRequested;
    if (weakExpired(weakSets[0]) && manager->completedSerial() == 3) ++checksPassed;
    else return fail("contiguousCompletionWatermark", VK_ERROR_INITIALIZATION_FAILED);
    cyclesCompleted = kSubmissionCount;

    // Re-adopt a fresh set at serial 4 to prove manager reuse after retirement.
    {
        bool injected = false;
        std::vector<std::weak_ptr<VulkanResourceObject>> weak;
        std::string error;
        VkResult failure = VK_SUCCESS;
        if (!createSlot(device, memoryProperties, *manager,
                        reuseSlot, 0, injected, weak, error, failure))
            return fail("createReusedResourceSet", failure);
        const WeakSet reuseWeak = weaken(reuseSlot);
        VkCommandBuffer reuseCommand = VK_NULL_HANDLE;
        if (!recordSlot(device, graphicsPool, reuseSlot, true, reuseCommand, r))
            return fail("recordReusedResourceSubmission", r);
        VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        r = vkCreateFence(device, &fci, nullptr, &fences[3]);
        if (r != VK_SUCCESS) return fail("createReuseFence", r);
        VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
        submit.commandBufferCount = 1;
        submit.pCommandBuffers = &reuseCommand;
        r = vkQueueSubmit(graphicsQueue, 1, &submit, fences[3]);
        if (r != VK_SUCCESS) return fail("submitReusedResourceSet", r);
        std::vector<VulkanResourceLease> uses = {
            reuseSlot.buffer, reuseSlot.image, reuseSlot.view, reuseSlot.sampler,
            reuseSlot.renderPass, reuseSlot.framebuffer, reuseSlot.descriptor
        };
        if (!manager->markResourceSubmissionUsed(4, uses, managerError))
            return fail("markReuseSubmission", VK_ERROR_INITIALIZATION_FAILED);
        // The submission manager owns the leases until fence collection.
        uses.clear();
        releaseSlot(reuseSlot);
        ++checksRequested;
        if (weakAlive(reuseWeak)) ++checksPassed;
        else return fail("reuseRetainedUntilFence", VK_ERROR_INITIALIZATION_FAILED);
        r = vkWaitForFences(device, 1, &fences[3], VK_TRUE, 10000000000ULL);
        if (r != VK_SUCCESS) return fail("waitReuseFence", r);
        if (!manager->collectCompletedSubmission(4, managerError))
            return fail("collectReuseSubmission", VK_ERROR_INITIALIZATION_FAILED);
        ++checksRequested;
        if (weakExpired(reuseWeak) && manager->completedSerial() == 4) ++checksPassed;
        else return fail("reuseReleaseAfterFence", VK_ERROR_INITIALIZATION_FAILED);
        vkFreeCommandBuffers(device, graphicsPool, 1, &reuseCommand);
    }

    // Teardown rejects outstanding owner leases, then succeeds after release.
    VkSamplerCreateInfo guardInfo{VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};
    guardInfo.magFilter = VK_FILTER_NEAREST;
    guardInfo.minFilter = VK_FILTER_NEAREST;
    guardInfo.mipmapMode = VK_SAMPLER_MIPMAP_MODE_NEAREST;
    guardInfo.addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    guardInfo.addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    guardInfo.addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    guardInfo.maxLod = 0.0f;
    r = vkCreateSampler(device, &guardInfo, nullptr, &rawTeardownSampler);
    if (r != VK_SUCCESS) return fail("createTeardownGuardSampler", r);
    if (!manager->adoptSampler(rawTeardownSampler, teardownGuard, managerError))
        return fail("adoptTeardownGuardSampler", VK_ERROR_INITIALIZATION_FAILED);
    rawTeardownSampler = VK_NULL_HANDLE;
    const bool rejected = !manager->resetAfterDeviceIdle(managerError) &&
        managerError == "vulkanOwnedResourceLeasesStillOwned" && manager->initialized();
    ++checksRequested;
    if (rejected) ++checksPassed;
    else return fail("teardownOutstandingLeaseGuard", VK_ERROR_INITIALIZATION_FAILED);
    teardownGuard.reset();
    const bool resetSucceeded = manager->resetAfterDeviceIdle(managerError);
    ++checksRequested;
    if (resetSucceeded && !manager->initialized()) ++checksPassed;
    else return fail("teardownAfterLeaseRelease", VK_ERROR_INITIALIZATION_FAILED);

    PeanutsVulkanResourceRegistryStats registryStats{};
    ++checksRequested;
    if (manager->resourceRegistryStats(registryStats) &&
        registryStats.active_resources == 0) ++checksPassed;
    else return fail("resourceRegistryEmptyAfterConcurrentRetirement",
                     VK_ERROR_INITIALIZATION_FAILED);

    std::ostringstream report;
    report << "{\"ok\":true,\"stage\":\"complete\""
           << ",\"cyclesRequested\":3,\"cyclesCompleted\":" << cyclesCompleted
           << ",\"checksPassed\":" << checksPassed
           << ",\"checksRequested\":" << checksRequested
           << ",\"queueSubmissions\":4,\"resourceKindsExercised\":7"
           << ",\"partialConstructionRollbackStages\":" << kPartialStages
           << ",\"independentQueueCompletion\":" << (independentQueue ? "true" : "false")
           << ",\"outOfOrderFenceCollection\":true"
           << ",\"contiguousCompletionWatermarkVerified\":true"
           << ",\"resourceManagerReuseAfterRetirement\":true"
           << ",\"teardownRejectedWithOutstandingLease\":true"
           << ",\"teardownSucceededAfterLeaseRelease\":true"
           << ",\"resourceRegistryEmptyAfterRetirement\":true"
           << ",\"resourceRegistryAllocatedSlots\":" << registryStats.allocated_slots
           << ",\"realOutOfMemoryFaultInjection\":false,\"fence\":\"VK_SUCCESS\"}";
    const std::string json = report.str();
    cleanup();
    return env->NewStringUTF(json.c_str());
}
