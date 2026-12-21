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

enum class BackendVertexFormat : uint8_t {
    Unsupported = 0,
    R32G32B32A32_SFLOAT = 1, R32G32B32A32_SINT = 2, R32G32B32A32_UINT = 3,
    R32G32B32_SFLOAT = 4, R32G32B32_SINT = 5, R32G32B32_UINT = 6,
    R16G16B16A16_SFLOAT = 7, R16G16B16A16_SNORM = 8, R16G16B16A16_UNORM = 9,
    R16G16B16A16_SINT = 10, R16G16B16A16_UINT = 11,
    R32G32_SFLOAT = 12, R32G32_SINT = 13, R32G32_UINT = 14,
    R16G16B16_SFLOAT = 15, R16G16B16_SNORM = 16, R16G16B16_UNORM = 17,
    R16G16B16_SINT = 18, R16G16B16_UINT = 19,
    R16G16B16A16_USCALED = 20, R16G16B16A16_SSCALED = 21,
    R8G8B8A8_UNORM = 22, R8G8B8A8_SNORM = 23, R8G8B8A8_UINT = 24, R8G8B8A8_SINT = 25,
    R16G16_SFLOAT = 26, R16G16_SNORM = 27, R16G16_UNORM = 28, R16G16_SINT = 29, R16G16_UINT = 30,
    R32_SFLOAT = 31, R32_SINT = 32, R32_UINT = 33,
    R8G8B8_UNORM = 34, R8G8B8_SNORM = 35, R8G8B8_UINT = 36, R8G8B8_SINT = 37,
    R8G8_UNORM = 38, R8G8_SNORM = 39, R8G8_UINT = 40, R8G8_SINT = 41,
    R16_SFLOAT = 42, R16_SNORM = 43, R16_UNORM = 44, R16_SINT = 45, R16_UINT = 46,
    R8_UNORM = 47, R8_SNORM = 48, R8_UINT = 49, R8_SINT = 50
};

static_assert(sizeof(BackendTopology) == sizeof(uint32_t));
static_assert(static_cast<uint32_t>(BackendTopology::PointList) == 0);
static_assert(static_cast<uint32_t>(BackendTopology::TriangleFan) == 5);
static_assert(static_cast<uint32_t>(BackendTopology::Unsupported) == 0xffffffffu);
static_assert(sizeof(BackendVertexFormat) == sizeof(uint8_t));
static_assert(static_cast<uint8_t>(BackendVertexFormat::Unsupported) == 0);
static_assert(static_cast<uint8_t>(BackendVertexFormat::R32G32B32A32_SFLOAT) == 1);
static_assert(static_cast<uint8_t>(BackendVertexFormat::R16G16B16A16_USCALED) == 20);
static_assert(static_cast<uint8_t>(BackendVertexFormat::R8_SINT) == 50);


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
