#pragma once
#include "maxwell_draw_state_validation.h"
#include "maxwell_render_state_capture.h"
#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <vector>

namespace peanuts::maxwell {

// Vulkan core VkPrimitiveTopology numeric values are mirrored without
// including Vulkan headers, keeping this descriptor host-testable.
enum class BackendTopology : uint32_t {
    PointList = 0, LineList = 1, LineStrip = 2,
    TriangleList = 3, TriangleStrip = 4, TriangleFan = 5,
    Unsupported = 0xffffffffu
};

enum class BackendVertexFormat : uint8_t { Unsupported, R32G32B32A32_SFLOAT, R32G32B32A32_SINT, R32G32B32A32_UINT, R32G32B32_SFLOAT, R32G32B32_SINT, R32G32B32_UINT, R16G16B16A16_SFLOAT, R16G16B16A16_SNORM, R16G16B16A16_UNORM, R16G16B16A16_SINT, R16G16B16A16_UINT, R32G32_SFLOAT, R32G32_SINT, R32G32_UINT, R16G16B16_SFLOAT, R16G16B16_SNORM, R16G16B16_UNORM, R16G16B16_SINT, R16G16B16_UINT, R16G16B16A16_USCALED, R16G16B16A16_SSCALED, R8G8B8A8_UNORM, R8G8B8A8_SNORM, R8G8B8A8_UINT, R8G8B8A8_SINT, R16G16_SFLOAT, R16G16_SNORM, R16G16_UNORM, R16G16_SINT, R16G16_UINT, R32_SFLOAT, R32_SINT, R32_UINT, R8G8B8_UNORM, R8G8B8_SNORM, R8G8B8_UINT, R8G8B8_SINT, R8G8_UNORM, R8G8_SNORM, R8G8_UINT, R8G8_SINT, R16_SFLOAT, R16_SNORM, R16_UNORM, R16_SINT, R16_UINT, R8_UNORM, R8_SNORM, R8_UINT, R8_SINT };

struct VertexAttributeDescription {
    uint8_t attributeIndex = 0;
    uint8_t bufferId = 0;
    uint16_t offsetBytes = 0;
    uint8_t rawComponentFormat = 0;
    uint8_t rawNumericType = 0;
    uint8_t byteWidth = 0;
    bool swapRedBlue = false;
    BackendVertexFormat backendFormat = BackendVertexFormat::Unsupported;
};

struct VertexBindingDescription {
    uint8_t bufferId = 0;
    uint32_t strideBytes = 0;
    uint64_t gpuAddress = 0;
    bool instanced = false;
    uint32_t divisor = 1;
    // Required byte extent from the bound buffer's offset, derived from the
    // highest validated vertex fetch for this stream.
    uint64_t requiredBytes = 0;
};

struct VulkanPipelineStateDescription {
    uint8_t rawMaxwellTopology = 0;
    BackendTopology topology = BackendTopology::Unsupported;
    uint32_t firstVertexOrIndex = 0;
    uint32_t elementCount = 0;
    bool indexed = false;
    uint8_t indexElementBytes = 0;
    // Guest GPU VA and bounded byte extent for the validated index fetch.
    // These are resource addresses, not pipeline-compatibility state.
    uint64_t indexGpuAddress = 0;
    uint64_t indexRequiredBytes = 0;
    // Raw Maxwell render-target/viewport/scissor state captured at this draw.
    std::shared_ptr<const MaxwellRenderStateSnapshot> renderState;
    std::vector<VertexBindingDescription> bindings;
    std::vector<VertexAttributeDescription> attributes;
    bool topologySupported = false;
    bool vertexFormatsSupported = false;
    bool rangesValidated = false;
    bool readyForVulkanPipeline = false;
    bool instanceRateSupported = true;
    uint64_t compatibilityKey = 0;
    std::string status;
};

// Describes the input-assembly/vertex-input subset and carries the raw render-state
// snapshot associated with each draw. It does not create VkPipeline objects, issue
// commands, or reinterpret unresolved Maxwell render-state semantics.
class MaxwellVulkanDrawDescriptionBuilder {
public:
    MaxwellVulkanDrawDescriptionBuilder(const MaxwellBState& state,
        peanuts::gpu::TegraGpuBufferValidation& buffers)
        : state_(state), buffers_(buffers) {}

    bool build(uint8_t subchannel, std::vector<VulkanPipelineStateDescription>& output);
    const std::string& error() const { return error_; }

    static BackendTopology mapTopology(uint8_t raw);
    static uint8_t componentByteWidth(uint8_t rawFormat);
    static BackendVertexFormat mapVertexFormat(uint8_t rawFormat, uint8_t numericType,
                                                bool swapRedBlue);
    static uint64_t pipelineCompatibilityKey(const VulkanPipelineStateDescription& desc);
private:
    const MaxwellBState& state_;
    peanuts::gpu::TegraGpuBufferValidation& buffers_;
    std::string error_;
};

} // namespace peanuts::maxwell
