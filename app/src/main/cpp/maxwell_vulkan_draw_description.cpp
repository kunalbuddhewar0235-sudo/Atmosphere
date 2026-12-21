#include "maxwell_vulkan_draw_description.h"
#include <algorithm>
#include <limits>

namespace peanuts::maxwell {

BackendTopology MaxwellVulkanDrawDescriptionBuilder::mapTopology(uint8_t raw) {
    return static_cast<BackendTopology>(peanuts_maxwell_map_topology(raw));
}

uint8_t MaxwellVulkanDrawDescriptionBuilder::componentByteWidth(uint8_t raw) {
    return peanuts_maxwell_component_byte_width(raw);
}

BackendVertexFormat MaxwellVulkanDrawDescriptionBuilder::mapVertexFormat(
    uint8_t raw, uint8_t numeric, bool swapRedBlue) {
    return static_cast<BackendVertexFormat>(
        peanuts_maxwell_map_vertex_format(raw, numeric, swapRedBlue ? 1u : 0u));
}

uint64_t MaxwellVulkanDrawDescriptionBuilder::pipelineCompatibilityKey(
    const VulkanPipelineStateDescription& desc) {
    uint64_t hash = 1469598103934665603ull;
    const auto byte = [&hash](uint8_t value) { hash ^= value; hash *= 1099511628211ull; };
    const auto word = [&byte](uint32_t value) {
        for (unsigned i = 0; i < 4; ++i) byte(static_cast<uint8_t>(value >> (i * 8u)));
    };
    byte(desc.rawMaxwellTopology);
    word(static_cast<uint32_t>(desc.topology));
    byte(desc.indexed ? 1u : 0u);
    byte(desc.indexElementBytes);
    word(static_cast<uint32_t>(desc.bindings.size()));
    for (const auto& b : desc.bindings) {
        byte(b.bufferId);
        word(b.strideBytes); byte(b.instanced ? 1u : 0u); word(b.divisor);
    }
    word(static_cast<uint32_t>(desc.attributes.size()));
    for (const auto& a : desc.attributes) {
        byte(a.attributeIndex); byte(a.bufferId);
        word(a.offsetBytes); word(static_cast<uint32_t>(a.backendFormat));
    }
    byte(desc.instanceRateSupported ? 1u : 0u);
    return hash;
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
        desc.renderState = diagnostic.draw.renderState;
        bool formatsOk = diagnostic.vertexBindingsComplete;
        bool rangesOk = diagnostic.allReferencedAddressesMapped;
        if (diagnostic.draw.indexed) {
            desc.indexGpuAddress = diagnostic.draw.indexGpuAddress;
            const uint64_t indexEnd = static_cast<uint64_t>(diagnostic.draw.first) +
                                      diagnostic.draw.count;
            desc.indexRequiredBytes = indexEnd * diagnostic.draw.indexElementBytes;
            if (desc.indexRequiredBytes == 0 ||
                desc.indexRequiredBytes > diagnostic.indexBufferBytes) {
                rangesOk = false;
            }
        }
        if (!diagnostic.draw.vertexInput) {
            error_ = "drawVertexInputSnapshotMissing";
            return false;
        }
        const auto& drawAttributes = diagnostic.draw.vertexInput->vertexAttributes;
        const auto& drawStreams = diagnostic.draw.vertexInput->vertexStreams;
        for (uint8_t i = 0; i < 32; ++i) {
            const auto& attr = drawAttributes[i];
            if (!attr.valid || !attr.active) continue;
            if (attr.bufferId >= 16) { formatsOk = false; continue; }
            const auto& stream = drawStreams[attr.bufferId];
            const uint8_t bytes = componentByteWidth(attr.componentFormat);
            const auto backendFormat = mapVertexFormat(attr.componentFormat, attr.numericType, attr.swapRedBlue);
            if (bytes == 0 || backendFormat == BackendVertexFormat::Unsupported ||
                attr.numericType < 1 || attr.numericType > 7 ||
                !stream.formatValid || !stream.enabled || stream.stride == 0 ||
                !stream.addressValid || !stream.limitValid ||
                static_cast<uint32_t>(attr.offset) + bytes > stream.stride) {
                formatsOk = false;
                continue;
            }
            VertexAttributeDescription a{};
            a.attributeIndex = i;
            a.bufferId = attr.bufferId;
            a.offsetBytes = attr.offset;
            a.rawComponentFormat = attr.componentFormat;
            a.rawNumericType = attr.numericType;
            a.byteWidth = bytes;
            a.swapRedBlue = attr.swapRedBlue;
            a.backendFormat = backendFormat;
            desc.attributes.push_back(a);

            const auto found = std::find_if(desc.bindings.begin(), desc.bindings.end(),
                [&](const VertexBindingDescription& b) { return b.bufferId == a.bufferId; });
            if (found == desc.bindings.end()) {
                VertexBindingDescription b{};
                b.bufferId = attr.bufferId;
                b.strideBytes = stream.stride;
                b.gpuAddress = stream.address;
                b.instanced = stream.perInstance;
                b.divisor = stream.divisorValid ? stream.divisor : 0;
                if (stream.perInstance) desc.instanceRateSupported = false;
                desc.bindings.push_back(b);
            } else if (found->strideBytes != stream.stride ||
                       found->gpuAddress != stream.address) {
                formatsOk = false;
            }
        }
        // Carry the validated per-stream byte extent into the Vulkan binding
        // stage. The bound VkBuffer must cover every byte fetched by the draw.
        for (auto& binding : desc.bindings) {
            const uint64_t lastVertex = diagnostic.draw.indexed
                ? diagnostic.maximumReferencedVertex
                : static_cast<uint64_t>(diagnostic.draw.first) + diagnostic.draw.count - 1u;
            uint64_t attributeEnd = 0;
            for (const auto& attribute : desc.attributes) {
                if (attribute.bufferId == binding.bufferId) {
                    attributeEnd = std::max(attributeEnd,
                        static_cast<uint64_t>(attribute.offsetBytes) + attribute.byteWidth);
                }
            }
            if (attributeEnd == 0 || binding.strideBytes == 0 ||
                lastVertex > (std::numeric_limits<uint64_t>::max() - attributeEnd) / binding.strideBytes) {
                formatsOk = false;
                binding.requiredBytes = 0;
            } else {
                binding.requiredBytes = lastVertex * binding.strideBytes + attributeEnd;
            }
        }
        desc.vertexFormatsSupported = formatsOk && !desc.attributes.empty();
        desc.rangesValidated = rangesOk && diagnostic.vertexFetchRangesValidated;
        desc.readyForVulkanPipeline = desc.topologySupported &&
            desc.vertexFormatsSupported && desc.rangesValidated && desc.instanceRateSupported;
        desc.compatibilityKey = pipelineCompatibilityKey(desc);
        if (!desc.topologySupported) desc.status = "unsupportedTopology";
        else if (!desc.vertexFormatsSupported) desc.status = "unsupportedOrInvalidVertexFormat";
        else if (diagnostic.draw.indexed && !diagnostic.vertexFetchRangesValidated)
            desc.status = "indexedVertexFetchRangeUnresolved";
        else if (!desc.instanceRateSupported) desc.status = "instanceRateNeedsDrawBoundsAndDivisorSupport";
        else if (!desc.rangesValidated) desc.status = "vertexFetchRangesNotValidated";
        else desc.status = "pipelineInputDescriptionReady";
        candidate.push_back(std::move(desc));
    }
    output.swap(candidate);
    return true;
}

} // namespace peanuts::maxwell
