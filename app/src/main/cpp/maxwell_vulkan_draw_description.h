#pragma once
#include "maxwell_draw_state_validation.h"
#include <cstddef>
#include <cstdint>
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

struct VertexAttributeDescription {
    bool bankB = false;
    uint8_t attributeIndex = 0;
    uint8_t stream = 0;
    uint16_t offsetBytes = 0;
    uint8_t rawComponentFormat = 0;
    uint8_t rawNumericType = 0;
    uint8_t byteWidth = 0;
    bool swapRedBlue = false;
};

struct VertexBindingDescription {
    bool bankB = false;
    uint8_t stream = 0;
    uint32_t strideBytes = 0;
    uint64_t gpuAddress = 0;
};

struct VulkanPipelineStateDescription {
    uint8_t rawMaxwellTopology = 0;
    BackendTopology topology = BackendTopology::Unsupported;
    uint32_t firstVertexOrIndex = 0;
    uint32_t elementCount = 0;
    bool indexed = false;
    uint8_t indexElementBytes = 0;
    std::vector<VertexBindingDescription> bindings;
    std::vector<VertexAttributeDescription> attributes;
    bool topologySupported = false;
    bool vertexFormatsStructurallyValid = false;
    bool rangesValidated = false;
    bool inputDescriptionStructurallyValid = false;
    std::string status;
};

// Describes only the input-assembly and vertex-input subset. It does not
// create VkPipeline objects, issue commands, or reinterpret instance/frequency
// and shader-interface semantics.
class MaxwellVulkanDrawDescriptionBuilder {
public:
    MaxwellVulkanDrawDescriptionBuilder(const MaxwellBState& state,
        peanuts::gpu::TegraGpuBufferValidation& buffers)
        : state_(state), buffers_(buffers) {}

    bool build(uint8_t subchannel, std::vector<VulkanPipelineStateDescription>& output);
    const std::string& error() const { return error_; }

    static BackendTopology mapTopology(uint8_t raw);
    static uint8_t componentByteWidth(uint8_t rawFormat);
private:
    const MaxwellBState& state_;
    peanuts::gpu::TegraGpuBufferValidation& buffers_;
    std::string error_;
};

} // namespace peanuts::maxwell
