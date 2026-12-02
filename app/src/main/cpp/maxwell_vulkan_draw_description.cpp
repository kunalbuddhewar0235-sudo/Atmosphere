#include "maxwell_vulkan_draw_description.h"
#include <algorithm>

namespace peanuts::maxwell {

BackendTopology MaxwellVulkanDrawDescriptionBuilder::mapTopology(uint8_t raw) {
    // NVB197 draw-method enum from Mesa's Maxwell-B class definitions.
    switch (raw) {
        case 0: return BackendTopology::PointList;
        case 1: return BackendTopology::LineList;
        case 3: return BackendTopology::LineStrip;
        case 4: return BackendTopology::TriangleList;
        case 5: return BackendTopology::TriangleStrip;
        case 6: return BackendTopology::TriangleFan;
        // Line loop, quads, quad strip, polygon, adjacency and patch
        // require explicit lowering/features and are not silently remapped.
        default: return BackendTopology::Unsupported;
    }
}

uint8_t MaxwellVulkanDrawDescriptionBuilder::componentByteWidth(uint8_t f) {
    switch (f) {
        case 0x01: return 16; // R32G32B32A32
        case 0x02: return 12; // R32G32B32
        case 0x03: return 8;  // R16G16B16A16
        case 0x04: return 8;  // R32G32
        case 0x05: return 6;  // R16G16B16
        case 0x2f: case 0x0a: case 0x33: case 0x30: case 0x31: case 0x0f:
        case 0x12: return 4;
        case 0x13: return 3;
        case 0x32: case 0x18: case 0x1b: return 2;
        case 0x1d: case 0x34: return 1;
        default: return 0;
    }
}

bool MaxwellVulkanDrawDescriptionBuilder::build(
    uint8_t subchannel, std::vector<VulkanPipelineStateDescription>& output) {
    error_.clear();
    if (subchannel >= 8) { error_ = "invalidSubchannel"; return false; }

    MaxwellDrawStateValidator validator(state_, buffers_);
    std::vector<DrawStateDiagnostic> diagnostics;
    if (!validator.build(subchannel, diagnostics)) {
        error_ = validator.error();
        return false;
    }

    std::vector<VulkanPipelineStateDescription> candidate;
    for (const auto& diagnostic : diagnostics) {
        VulkanPipelineStateDescription desc{};
        desc.rawMaxwellTopology = diagnostic.draw.topology;
        desc.topology = mapTopology(diagnostic.draw.topology);
        desc.topologySupported = desc.topology != BackendTopology::Unsupported;
        desc.firstVertexOrIndex = diagnostic.draw.first;
        desc.elementCount = diagnostic.draw.count;
        desc.indexed = diagnostic.draw.indexed;
        desc.indexElementBytes = diagnostic.draw.indexElementBytes;

        bool formatsOk = diagnostic.vertexBindingsComplete;
        bool rangesOk = diagnostic.allReferencedAddressesMapped;
        for (uint8_t bank = 0; bank < 2; ++bank) {
            for (uint8_t i = 0; i < 16; ++i) {
                const auto& attr = state_.vertexAttribute(subchannel, bank != 0, i);
                if (!attr.valid || !attr.active) continue;
                const auto& stream = state_.vertexStream(subchannel, bank != 0, attr.stream);
                const uint8_t bytes = componentByteWidth(attr.componentFormat);
                // Numeric type 0 is explicitly marked deprecated/unused in
                // NVB197. Only the documented 1..7 values are structurally valid.
                if (bytes == 0 || attr.numericType < 1 || attr.numericType > 7 ||
                    !stream.formatValid || !stream.enabled || stream.stride == 0 ||
                    static_cast<uint32_t>(attr.offset) + bytes > stream.stride) {
                    formatsOk = false;
                    continue;
                }
                VertexAttributeDescription a{};
                a.bankB = bank != 0;
                a.attributeIndex = i;
                a.stream = attr.stream;
                a.offsetBytes = attr.offset;
                a.rawComponentFormat = attr.componentFormat;
                a.rawNumericType = attr.numericType;
                a.byteWidth = bytes;
                a.swapRedBlue = attr.swapRedBlue;
                desc.attributes.push_back(a);

                const auto found = std::find_if(desc.bindings.begin(), desc.bindings.end(),
                    [&](const VertexBindingDescription& b) {
                        return b.bankB == a.bankB && b.stream == a.stream;
                    });
                if (found == desc.bindings.end()) {
                    VertexBindingDescription b{};
                    b.bankB = bank != 0;
                    b.stream = attr.stream;
                    b.strideBytes = stream.stride;
                    b.gpuAddress = stream.address;
                    desc.bindings.push_back(b);
                } else if (found->strideBytes != stream.stride ||
                           found->gpuAddress != stream.address) {
                    formatsOk = false;
                }
            }
        }
        desc.vertexFormatsStructurallyValid = formatsOk && !desc.attributes.empty();
        desc.rangesValidated = rangesOk;
        desc.inputDescriptionStructurallyValid = desc.topologySupported &&
            desc.vertexFormatsStructurallyValid && desc.rangesValidated;
        if (!desc.topologySupported) desc.status = "unsupportedTopology";
        else if (!desc.vertexFormatsStructurallyValid) desc.status = "unsupportedOrInvalidVertexFormat";
        else if (!desc.rangesValidated) desc.status = "bufferRangesNotValidated";
        else desc.status = "inputDescriptionStructurallyValid";
        candidate.push_back(std::move(desc));
    }
    output.swap(candidate);
    return true;
}

} // namespace peanuts::maxwell
