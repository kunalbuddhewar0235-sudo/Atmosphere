#include "vulkan_pipeline_cache.h"
#include <algorithm>
#include <array>
#include <new>
#include <stdexcept>
#include <utility>

namespace peanuts::vulkan {
namespace {
void setAllocationFailure(std::string& error, const char* message) noexcept {
    error.clear();
    try {
        error.assign(message);
    } catch (...) {
        error.clear();
    }
}

VkFormat toVkFormat(peanuts::maxwell::BackendVertexFormat format) {
    using F = peanuts::maxwell::BackendVertexFormat;
    switch (format) {
        case F::R32G32B32A32_SFLOAT: return VK_FORMAT_R32G32B32A32_SFLOAT;
        case F::R32G32B32A32_SINT: return VK_FORMAT_R32G32B32A32_SINT;
        case F::R32G32B32A32_UINT: return VK_FORMAT_R32G32B32A32_UINT;
        case F::R32G32B32_SFLOAT: return VK_FORMAT_R32G32B32_SFLOAT;
        case F::R32G32B32_SINT: return VK_FORMAT_R32G32B32_SINT;
        case F::R32G32B32_UINT: return VK_FORMAT_R32G32B32_UINT;
        case F::R16G16B16A16_SFLOAT: return VK_FORMAT_R16G16B16A16_SFLOAT;
        case F::R16G16B16A16_SNORM: return VK_FORMAT_R16G16B16A16_SNORM;
        case F::R16G16B16A16_UNORM: return VK_FORMAT_R16G16B16A16_UNORM;
        case F::R16G16B16A16_SINT: return VK_FORMAT_R16G16B16A16_SINT;
        case F::R16G16B16A16_UINT: return VK_FORMAT_R16G16B16A16_UINT;
        case F::R16G16B16A16_USCALED: return VK_FORMAT_R16G16B16A16_USCALED;
        case F::R16G16B16A16_SSCALED: return VK_FORMAT_R16G16B16A16_SSCALED;
        case F::R32G32_SFLOAT: return VK_FORMAT_R32G32_SFLOAT;
        case F::R32G32_SINT: return VK_FORMAT_R32G32_SINT;
        case F::R32G32_UINT: return VK_FORMAT_R32G32_UINT;
        case F::R16G16B16_SFLOAT: return VK_FORMAT_R16G16B16_SFLOAT;
        case F::R16G16B16_SNORM: return VK_FORMAT_R16G16B16_SNORM;
        case F::R16G16B16_UNORM: return VK_FORMAT_R16G16B16_UNORM;
        case F::R16G16B16_SINT: return VK_FORMAT_R16G16B16_SINT;
        case F::R16G16B16_UINT: return VK_FORMAT_R16G16B16_UINT;
        case F::R16G16_SNORM: return VK_FORMAT_R16G16_SNORM;
        case F::R16G16_UNORM: return VK_FORMAT_R16G16_UNORM;
        case F::R16G16_SINT: return VK_FORMAT_R16G16_SINT;
        case F::R16G16_UINT: return VK_FORMAT_R16G16_UINT;
        case F::R16G16_SFLOAT: return VK_FORMAT_R16G16_SFLOAT;
        case F::R32_SFLOAT: return VK_FORMAT_R32_SFLOAT;
        case F::R32_SINT: return VK_FORMAT_R32_SINT;
        case F::R32_UINT: return VK_FORMAT_R32_UINT;
        case F::R8G8B8A8_UNORM: return VK_FORMAT_R8G8B8A8_UNORM;
        case F::R8G8B8A8_SNORM: return VK_FORMAT_R8G8B8A8_SNORM;
        case F::R8G8B8A8_UINT: return VK_FORMAT_R8G8B8A8_UINT;
        case F::R8G8B8A8_SINT: return VK_FORMAT_R8G8B8A8_SINT;
        case F::R8G8B8_UNORM: return VK_FORMAT_R8G8B8_UNORM;
        case F::R8G8B8_SNORM: return VK_FORMAT_R8G8B8_SNORM;
        case F::R8G8B8_UINT: return VK_FORMAT_R8G8B8_UINT;
        case F::R8G8B8_SINT: return VK_FORMAT_R8G8B8_SINT;
        case F::R8G8_UNORM: return VK_FORMAT_R8G8_UNORM;
        case F::R8G8_SNORM: return VK_FORMAT_R8G8_SNORM;
        case F::R8G8_UINT: return VK_FORMAT_R8G8_UINT;
        case F::R8G8_SINT: return VK_FORMAT_R8G8_SINT;
        case F::R16_SFLOAT: return VK_FORMAT_R16_SFLOAT;
        case F::R16_SNORM: return VK_FORMAT_R16_SNORM;
        case F::R16_UNORM: return VK_FORMAT_R16_UNORM;
        case F::R16_SINT: return VK_FORMAT_R16_SINT;
        case F::R16_UINT: return VK_FORMAT_R16_UINT;
        case F::R8_UNORM: return VK_FORMAT_R8_UNORM;
        case F::R8_SNORM: return VK_FORMAT_R8_SNORM;
        case F::R8_UINT: return VK_FORMAT_R8_UINT;
        case F::R8_SINT: return VK_FORMAT_R8_SINT;
        default: return VK_FORMAT_UNDEFINED;
    }
}
}

bool buildVertexInputState(
    VkPhysicalDevice physicalDevice,
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    VertexInputState& output, std::string& error) {
    error.clear();
    try {
        if (physicalDevice == VK_NULL_HANDLE) { error = "invalidPhysicalDevice"; return false; }
        if (!description.readyForVulkanPipeline) {
            error = "drawDescriptionNotReadyForVulkanPipeline"; return false;
        }
        VkPhysicalDeviceProperties deviceProperties{};
        vkGetPhysicalDeviceProperties(physicalDevice, &deviceProperties);
        const auto& limits = deviceProperties.limits;
        if (description.bindings.size() > limits.maxVertexInputBindings ||
            description.attributes.size() > limits.maxVertexInputAttributes) {
            error = "vertexInputCountExceedsDeviceLimits";
            return false;
        }

        VertexInputState candidate;
        try {
            // Complete all host metadata reservations before publishing output or
            // making any Vulkan pipeline call. The following pushes are bounded
            // by these capacities.
            candidate.bindings.reserve(description.bindings.size());
            candidate.attributes.reserve(description.attributes.size());
        } catch (const std::bad_alloc&) {
            setAllocationFailure(error, "vertexInputMetadataAllocationFailed");
            return false;
        } catch (const std::length_error&) {
            setAllocationFailure(error, "vertexInputMetadataCapacityExceeded");
            return false;
        }
        std::array<bool, 256> seenBindings{};
        std::array<bool, 256> seenLocations{};
        for (const auto& binding : description.bindings) {
            if (binding.instanced) { error = "instanceRateRequiresValidatedDrawBounds"; return false; }
            if (binding.bufferId >= limits.maxVertexInputBindings ||
                seenBindings[binding.bufferId]) {
                error = "invalidOrDuplicateVertexInputBinding";
                return false;
            }
            if (binding.strideBytes > limits.maxVertexInputBindingStride) {
                error = "vertexInputBindingStrideExceedsDeviceLimit";
                return false;
            }
            seenBindings[binding.bufferId] = true;
            VkVertexInputBindingDescription b{};
            b.binding = binding.bufferId;
            b.stride = binding.strideBytes;
            b.inputRate = VK_VERTEX_INPUT_RATE_VERTEX;
            candidate.bindings.push_back(b);
        }
        for (const auto& attribute : description.attributes) {
            if (attribute.attributeIndex >= limits.maxVertexInputAttributes ||
                seenLocations[attribute.attributeIndex]) {
                error = "invalidOrDuplicateVertexInputAttributeLocation";
                return false;
            }
            if (!seenBindings[attribute.bufferId]) {
                error = "vertexInputAttributeReferencesMissingBinding";
                return false;
            }
            if (attribute.offsetBytes > limits.maxVertexInputAttributeOffset) {
                error = "vertexInputAttributeOffsetExceedsDeviceLimit";
                return false;
            }
            seenLocations[attribute.attributeIndex] = true;
            const VkFormat format = toVkFormat(attribute.backendFormat);
            if (format == VK_FORMAT_UNDEFINED) { error = "unsupportedVkVertexFormat"; return false; }
            VkFormatProperties properties{};
            vkGetPhysicalDeviceFormatProperties(physicalDevice, format, &properties);
            if ((properties.bufferFeatures & VK_FORMAT_FEATURE_VERTEX_BUFFER_BIT) == 0) {
                error = "vertexFormatNotSupportedByDevice"; return false;
            }
            VkVertexInputAttributeDescription a{};
            a.location = attribute.attributeIndex;
            a.binding = attribute.bufferId;
            a.format = format;
            a.offset = attribute.offsetBytes;
            candidate.attributes.push_back(a);
        }
        candidate.createInfo.vertexBindingDescriptionCount =
            static_cast<uint32_t>(candidate.bindings.size());
        candidate.createInfo.pVertexBindingDescriptions =
            candidate.bindings.empty() ? nullptr : candidate.bindings.data();
        candidate.createInfo.vertexAttributeDescriptionCount =
            static_cast<uint32_t>(candidate.attributes.size());
        candidate.createInfo.pVertexAttributeDescriptions =
            candidate.attributes.empty() ? nullptr : candidate.attributes.data();
        output = std::move(candidate);
        // Rebind pointers after move so the create-info always references output vectors.
        output.createInfo.pVertexBindingDescriptions =
            output.bindings.empty() ? nullptr : output.bindings.data();
        output.createInfo.pVertexAttributeDescriptions =
            output.attributes.empty() ? nullptr : output.attributes.data();
        return true;    } catch (const std::bad_alloc&) {
        setAllocationFailure(error, "vertexInputMetadataAllocationFailed");
        return false;
    } catch (const std::length_error&) {
        setAllocationFailure(error, "vertexInputMetadataCapacityExceeded");
        return false;
    }

}

PipelineCache::~PipelineCache() { reset(); }

bool PipelineCache::initialize(const void* initialData, size_t initialDataBytes) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (cache_ != VK_NULL_HANDLE) return true;
    if (device_ == VK_NULL_HANDLE || (initialDataBytes != 0 && initialData == nullptr))
        return false;
    VkPipelineCacheCreateInfo info{VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO};
    info.initialDataSize = initialDataBytes;
    info.pInitialData = initialData;
    return vkCreatePipelineCache(device_, &info, nullptr, &cache_) == VK_SUCCESS;
}

bool PipelineCache::createGraphicsPipeline(
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    const VkGraphicsPipelineCreateInfo& baseInfo,
    VkPipeline& pipeline, std::string& error) {
    error.clear();
    try {
        pipeline = VK_NULL_HANDLE;
        VertexInputState vertexInput;
        if (!buildVertexInputState(physicalDevice_, description, vertexInput, error))
            return false;
        if (baseInfo.sType != VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO ||
            baseInfo.pStages == nullptr || baseInfo.stageCount == 0 ||
            baseInfo.pInputAssemblyState == nullptr || !description.topologySupported ||
            static_cast<uint32_t>(description.topology) > static_cast<uint32_t>(peanuts::maxwell::BackendTopology::TriangleFan) ||
            baseInfo.layout == VK_NULL_HANDLE || baseInfo.renderPass == VK_NULL_HANDLE) {
            error = "incompleteGraphicsPipelineCreateInfo";
            return false;
        }
        VkGraphicsPipelineCreateInfo info = baseInfo;
        VkPipelineInputAssemblyStateCreateInfo inputAssembly = *baseInfo.pInputAssemblyState;
        inputAssembly.topology = static_cast<VkPrimitiveTopology>(description.topology);
        info.pInputAssemblyState = &inputAssembly;
        info.pVertexInputState = &vertexInput.createInfo;
        std::lock_guard<std::mutex> lock(mutex_);
        if (cache_ == VK_NULL_HANDLE) { error = "pipelineCacheNotInitialized"; return false; }
        const VkResult result = vkCreateGraphicsPipelines(
            device_, cache_, 1, &info, nullptr, &pipeline);
        if (result != VK_SUCCESS) {
            error = "vkCreateGraphicsPipelines:" + std::to_string(result);
            pipeline = VK_NULL_HANDLE;
            return false;
        }
        return true;    } catch (const std::bad_alloc&) {
        pipeline = VK_NULL_HANDLE;
        setAllocationFailure(error, "graphicsPipelineMetadataAllocationFailed");
        return false;
    } catch (const std::length_error&) {
        pipeline = VK_NULL_HANDLE;
        setAllocationFailure(error, "graphicsPipelineMetadataCapacityExceeded");
        return false;
    }

}

bool PipelineCache::createGraphicsPipelineRaw(
    const VkGraphicsPipelineCreateInfo& createInfo,
    VkPipeline& pipeline, std::string& error) {
    error.clear();
    try {
        pipeline = VK_NULL_HANDLE;
        if (createInfo.sType != VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO ||
            createInfo.pStages == nullptr || createInfo.stageCount == 0 ||
            createInfo.layout == VK_NULL_HANDLE || createInfo.renderPass == VK_NULL_HANDLE) {
            error = "incompleteRawGraphicsPipelineCreateInfo";
            return false;
        }

        std::lock_guard<std::mutex> lock(mutex_);
        if (cache_ == VK_NULL_HANDLE) {
            error = "pipelineCacheNotInitialized";
            return false;
        }
        const VkResult result = vkCreateGraphicsPipelines(
            device_, cache_, 1, &createInfo, nullptr, &pipeline);
        if (result != VK_SUCCESS) {
            error = "vkCreateGraphicsPipelines:" + std::to_string(result);
            pipeline = VK_NULL_HANDLE;
            return false;
        }
        return true;    } catch (const std::bad_alloc&) {
        pipeline = VK_NULL_HANDLE;
        setAllocationFailure(error, "rawGraphicsPipelineMetadataAllocationFailed");
        return false;
    } catch (const std::length_error&) {
        pipeline = VK_NULL_HANDLE;
        setAllocationFailure(error, "rawGraphicsPipelineMetadataCapacityExceeded");
        return false;
    }

}

std::vector<uint8_t> PipelineCache::exportCacheData(std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    try {
        if (cache_ == VK_NULL_HANDLE) { error = "pipelineCacheNotInitialized"; return {}; }
        size_t bytes = 0;
        VkResult result = vkGetPipelineCacheData(device_, cache_, &bytes, nullptr);
        if (result != VK_SUCCESS || bytes == 0) {
            error = "pipelineCacheDataSizeFailed"; return {};
        }
        std::vector<uint8_t> data;
        try {
            data.resize(bytes);
        } catch (const std::bad_alloc&) {
            setAllocationFailure(error, "pipelineCacheHostAllocationFailed");
            return {};
        } catch (const std::length_error&) {
            setAllocationFailure(error, "pipelineCacheHostCapacityExceeded");
            return {};
        }
        result = vkGetPipelineCacheData(device_, cache_, &bytes, data.data());
        if (result != VK_SUCCESS) { error = "pipelineCacheDataReadFailed"; return {}; }
        data.resize(bytes);
        return data;    } catch (const std::bad_alloc&) {
        setAllocationFailure(error, "pipelineCacheHostAllocationFailed");
        return {};
    } catch (const std::length_error&) {
        setAllocationFailure(error, "pipelineCacheHostCapacityExceeded");
        return {};
    }

}

void PipelineCache::reset() {
    std::lock_guard<std::mutex> lock(mutex_);
    if (device_ != VK_NULL_HANDLE && cache_ != VK_NULL_HANDLE)
        vkDestroyPipelineCache(device_, cache_, nullptr);
    cache_ = VK_NULL_HANDLE;
}

} // namespace peanuts::vulkan
