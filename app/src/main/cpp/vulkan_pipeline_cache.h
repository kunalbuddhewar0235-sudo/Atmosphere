#pragma once
#include "maxwell_vulkan_draw_description.h"
#include <vulkan/vulkan.h>
#include <mutex>
#include <string>
#include <vector>

namespace peanuts::vulkan {

struct VertexInputState {
    std::vector<VkVertexInputBindingDescription> bindings;
    std::vector<VkVertexInputAttributeDescription> attributes;
    VkPipelineVertexInputStateCreateInfo createInfo{
        VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
};

bool buildVertexInputState(
    VkPhysicalDevice physicalDevice,
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    VertexInputState& output, std::string& error);

class PipelineCache {
public:
    PipelineCache(VkPhysicalDevice physicalDevice, VkDevice device)
        : physicalDevice_(physicalDevice), device_(device) {}
    ~PipelineCache();
    PipelineCache(const PipelineCache&) = delete;
    PipelineCache& operator=(const PipelineCache&) = delete;

    bool initialize(const void* initialData = nullptr, size_t initialDataBytes = 0);
    bool createGraphicsPipeline(
        const peanuts::maxwell::VulkanPipelineStateDescription& description,
        const VkGraphicsPipelineCreateInfo& baseInfo,
        VkPipeline& pipeline, std::string& error);
    bool createGraphicsPipelineRaw(
        const VkGraphicsPipelineCreateInfo& createInfo,
        VkPipeline& pipeline, std::string& error);
    std::vector<uint8_t> exportCacheData(std::string& error);
    void reset();

private:
    VkPhysicalDevice physicalDevice_ = VK_NULL_HANDLE;
    VkDevice device_ = VK_NULL_HANDLE;
    VkPipelineCache cache_ = VK_NULL_HANDLE;
    std::mutex mutex_;
};

} // namespace peanuts::vulkan
