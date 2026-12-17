#include "vulkan_pipeline_cache.h"

#include <cassert>
#include <cstdint>
#include <string>

namespace {
VkPhysicalDevice fakePhysicalDevice() {
    return reinterpret_cast<VkPhysicalDevice>(uintptr_t{1});
}

bool g_vertexFormatSupported = true;
uint32_t g_propertiesQueries = 0;
uint32_t g_formatQueries = 0;

peanuts::maxwell::VulkanPipelineStateDescription validDescription() {
    peanuts::maxwell::VulkanPipelineStateDescription description{};
    description.readyForVulkanPipeline = true;

    peanuts::maxwell::VertexBindingDescription binding{};
    binding.bufferId = 0;
    binding.strideBytes = 16;
    description.bindings.push_back(binding);

    peanuts::maxwell::VertexAttributeDescription attribute{};
    attribute.attributeIndex = 0;
    attribute.bufferId = 0;
    attribute.backendFormat =
        peanuts::maxwell::BackendVertexFormat::R32G32B32A32_SFLOAT;
    description.attributes.push_back(attribute);
    return description;
}

void expectFailure(
    const peanuts::maxwell::VulkanPipelineStateDescription& description,
    const char* expectedError) {
    peanuts::vulkan::VertexInputState output;
    std::string error;
    const bool originalFormatSupport = g_vertexFormatSupported;
    g_vertexFormatSupported = true;
    const bool seeded = peanuts::vulkan::buildVertexInputState(
        fakePhysicalDevice(), validDescription(), output, error);
    g_vertexFormatSupported = originalFormatSupport;
    assert(seeded);
    assert(output.bindings.size() == 1);
    assert(output.attributes.size() == 1);

    const auto* oldBindingPointer = output.createInfo.pVertexBindingDescriptions;
    const auto* oldAttributePointer = output.createInfo.pVertexAttributeDescriptions;
    const auto oldBinding = output.bindings.front();
    const auto oldAttribute = output.attributes.front();

    assert(!peanuts::vulkan::buildVertexInputState(
        fakePhysicalDevice(), description, output, error));
    assert(error == expectedError);

    // A rejected candidate must not partially replace caller-owned state.
    assert(output.bindings.size() == 1);
    assert(output.attributes.size() == 1);
    assert(output.bindings.front().binding == oldBinding.binding);
    assert(output.attributes.front().location == oldAttribute.location);
    assert(output.createInfo.pVertexBindingDescriptions == oldBindingPointer);
    assert(output.createInfo.pVertexAttributeDescriptions == oldAttributePointer);
    assert(output.createInfo.pVertexBindingDescriptions == output.bindings.data());
    assert(output.createInfo.pVertexAttributeDescriptions == output.attributes.data());
}
} // namespace

extern "C" VKAPI_ATTR void VKAPI_CALL vkGetPhysicalDeviceProperties(
    VkPhysicalDevice physicalDevice, VkPhysicalDeviceProperties* properties) {
    assert(physicalDevice == fakePhysicalDevice());
    assert(properties != nullptr);
    ++g_propertiesQueries;
    *properties = {};
    properties->limits.maxVertexInputBindings = 16;
    properties->limits.maxVertexInputAttributes = 16;
    properties->limits.maxVertexInputBindingStride = 2048;
    properties->limits.maxVertexInputAttributeOffset = 2047;
}

extern "C" VKAPI_ATTR void VKAPI_CALL vkGetPhysicalDeviceFormatProperties(
    VkPhysicalDevice physicalDevice, VkFormat format, VkFormatProperties* properties) {
    assert(physicalDevice == fakePhysicalDevice());
    assert(format == VK_FORMAT_R32G32B32A32_SFLOAT);
    assert(properties != nullptr);
    ++g_formatQueries;
    *properties = {};
    properties->bufferFeatures = g_vertexFormatSupported
        ? VK_FORMAT_FEATURE_VERTEX_BUFFER_BIT
        : 0;
}

int main() {
    using peanuts::maxwell::BackendVertexFormat;
    using peanuts::vulkan::VertexInputState;
    using peanuts::vulkan::buildVertexInputState;

    std::string error;
    VertexInputState output;
    auto valid = validDescription();
    assert(buildVertexInputState(fakePhysicalDevice(), valid, output, error));
    assert(error.empty());
    assert(output.bindings.size() == 1);
    assert(output.attributes.size() == 1);
    assert(output.createInfo.vertexBindingDescriptionCount == 1);
    assert(output.createInfo.vertexAttributeDescriptionCount == 1);
    assert(output.createInfo.pVertexBindingDescriptions == output.bindings.data());
    assert(output.createInfo.pVertexAttributeDescriptions == output.attributes.data());
    assert(output.attributes.front().format == VK_FORMAT_R32G32B32A32_SFLOAT);
    assert(g_propertiesQueries == 1);
    assert(g_formatQueries == 1);

    assert(!buildVertexInputState(VK_NULL_HANDLE, valid, output, error));
    assert(error == "invalidPhysicalDevice");

    auto notReady = valid;
    notReady.readyForVulkanPipeline = false;
    expectFailure(notReady, "drawDescriptionNotReadyForVulkanPipeline");

    auto tooManyBindings = valid;
    for (uint8_t id = 1; id <= 16; ++id) {
        auto binding = tooManyBindings.bindings.front();
        binding.bufferId = id;
        tooManyBindings.bindings.push_back(binding);
    }
    expectFailure(tooManyBindings, "vertexInputCountExceedsDeviceLimits");

    auto tooManyAttributes = valid;
    for (uint8_t location = 1; location <= 16; ++location) {
        auto attribute = tooManyAttributes.attributes.front();
        attribute.attributeIndex = location;
        tooManyAttributes.attributes.push_back(attribute);
    }
    expectFailure(tooManyAttributes, "vertexInputCountExceedsDeviceLimits");

    auto invalidBindingId = valid;
    invalidBindingId.bindings.front().bufferId = 16;
    expectFailure(invalidBindingId, "invalidOrDuplicateVertexInputBinding");

    auto duplicateBindingId = valid;
    duplicateBindingId.bindings.push_back(duplicateBindingId.bindings.front());
    expectFailure(duplicateBindingId, "invalidOrDuplicateVertexInputBinding");

    auto excessiveStride = valid;
    excessiveStride.bindings.front().strideBytes = 2049;
    expectFailure(excessiveStride, "vertexInputBindingStrideExceedsDeviceLimit");

    auto invalidAttributeLocation = valid;
    invalidAttributeLocation.attributes.front().attributeIndex = 16;
    expectFailure(invalidAttributeLocation, "invalidOrDuplicateVertexInputAttributeLocation");

    auto duplicateAttributeLocation = valid;
    duplicateAttributeLocation.attributes.push_back(
        duplicateAttributeLocation.attributes.front());
    expectFailure(duplicateAttributeLocation, "invalidOrDuplicateVertexInputAttributeLocation");

    auto missingBinding = valid;
    missingBinding.attributes.front().bufferId = 1;
    expectFailure(missingBinding, "vertexInputAttributeReferencesMissingBinding");

    auto excessiveOffset = valid;
    excessiveOffset.attributes.front().offsetBytes = 2048;
    expectFailure(excessiveOffset, "vertexInputAttributeOffsetExceedsDeviceLimit");

    auto unsupportedFormat = valid;
    unsupportedFormat.attributes.front().backendFormat = BackendVertexFormat::Unsupported;
    expectFailure(unsupportedFormat, "unsupportedVkVertexFormat");

    g_vertexFormatSupported = false;
    expectFailure(valid, "vertexFormatNotSupportedByDevice");
    g_vertexFormatSupported = true;

    auto unsupportedInstanceRate = valid;
    unsupportedInstanceRate.bindings.front().instanced = true;
    expectFailure(unsupportedInstanceRate, "instanceRateRequiresValidatedDrawBounds");

    return 0;
}
