#include "maxwell_vulkan_draw_description.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>
using namespace peanuts::maxwell;
using peanuts::gpu::TegraGpuAddressSpace;
using peanuts::gpu::TegraGpuBufferValidation;

static void method(std::vector<uint32_t>& words, uint16_t m, uint32_t v) {
    words.push_back((5u << 29u) | (1u << 16u) | (m >> 2u)); words.push_back(v);
}
int main() {
    assert(MaxwellVulkanDrawDescriptionBuilder::mapTopology(0)==BackendTopology::PointList);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapTopology(1)==BackendTopology::LineList);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapTopology(2)==BackendTopology::Unsupported);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapTopology(3)==BackendTopology::LineStrip);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapTopology(4)==BackendTopology::TriangleList);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapTopology(5)==BackendTopology::TriangleStrip);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapTopology(6)==BackendTopology::TriangleFan);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapTopology(14)==BackendTopology::Unsupported);
    assert(MaxwellVulkanDrawDescriptionBuilder::componentByteWidth(0x01)==16);
    assert(MaxwellVulkanDrawDescriptionBuilder::componentByteWidth(0x13)==3);
    assert(MaxwellVulkanDrawDescriptionBuilder::componentByteWidth(0x1d)==1);
    assert(MaxwellVulkanDrawDescriptionBuilder::componentByteWidth(0x3f)==0);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapVertexFormat(0x02,7,false)==BackendVertexFormat::R32G32B32_SFLOAT);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapVertexFormat(0x03,2,false)==BackendVertexFormat::R16G16B16A16_UNORM);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapVertexFormat(0x0f,7,false)==BackendVertexFormat::R16G16_SFLOAT);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapVertexFormat(0x0a,4,false)==BackendVertexFormat::R8G8B8A8_UINT);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapVertexFormat(0x02,7,true)==BackendVertexFormat::Unsupported);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapVertexFormat(0x1b,1,false)==BackendVertexFormat::R16_SNORM);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapVertexFormat(0x1b,2,false)==BackendVertexFormat::R16_UNORM);
    assert(MaxwellVulkanDrawDescriptionBuilder::mapVertexFormat(0x31,7,false)==BackendVertexFormat::Unsupported);

    TegraGpuAddressSpace as;
    assert(as.addVaRegion(0x10000000,0x1000,16));
    assert(as.registerMetadataMemory(21, 0x10000));
    uint64_t va=0;
    assert(as.allocateSpace(16,0x1000,0x1000,va));
    assert(as.mapBufferAt(21,0,0x10000,va));
    TegraGpuBufferValidation buffers(as);

    std::vector<uint32_t> words;
    method(words,0x0000,kMaxwellBClassId);
    // A0 active, R32G32B32 (12 bytes), FLOAT numeric type.
    method(words,0x1160,(2u<<21u)|(7u<<27u));
    // Stream 0: stride 16, enabled, mapped GPU VA.
    method(words,0x1c00,0x1010u);
    method(words,0x1c04,0u);
    method(words,0x1c08,static_cast<uint32_t>(va));
    method(words,0x1f00,static_cast<uint32_t>(va>>32u));
    method(words,0x1f04,static_cast<uint32_t>(va+0xffff));
    method(words,0x1880,0u);
    method(words,0x0d74,0u);
    method(words,0x1618,4u);
    method(words,0x0d78,3u);
    auto decoded=decodePushbuffer(words.data(),words.size());
    assert(decoded.ok);
    MaxwellBState state;
    assert(state.apply(decoded).ok);
    MaxwellVulkanDrawDescriptionBuilder builder(state,buffers);
    std::vector<VulkanPipelineStateDescription> descriptions;
    assert(builder.build(0,descriptions));
    assert(descriptions.size()==1);
    assert(descriptions[0].topology==BackendTopology::TriangleList);
    assert(descriptions[0].topologySupported);
    assert(descriptions[0].vertexFormatsSupported);
    assert(descriptions[0].rangesValidated);
    assert(descriptions[0].readyForVulkanPipeline);
    assert(descriptions[0].attributes.size()==1);
    assert(descriptions[0].attributes[0].byteWidth==12);
    assert(descriptions[0].attributes[0].backendFormat==BackendVertexFormat::R32G32B32_SFLOAT);
    assert(descriptions[0].compatibilityKey!=0);
    auto addressOnlyChange=descriptions[0];
    addressOnlyChange.bindings[0].gpuAddress+=0x1000;
    assert(MaxwellVulkanDrawDescriptionBuilder::pipelineCompatibilityKey(addressOnlyChange)==descriptions[0].compatibilityKey);
    auto strideChange=descriptions[0];
    strideChange.bindings[0].strideBytes++;
    assert(MaxwellVulkanDrawDescriptionBuilder::pipelineCompatibilityKey(strideChange)!=descriptions[0].compatibilityKey);
    assert(descriptions[0].bindings.size()==1);

    // A valid Maxwell line-loop code is not silently coerced to a Vulkan topology.
    std::vector<uint32_t> unsupportedWords;
    method(unsupportedWords,0x0000,kMaxwellBClassId);
    method(unsupportedWords,0x1160,(2u<<21u)|(7u<<27u));
    method(unsupportedWords,0x1c00,0x1010u);
    method(unsupportedWords,0x1c04,0u);
    method(unsupportedWords,0x1c08,static_cast<uint32_t>(va));
    method(unsupportedWords,0x1f00,static_cast<uint32_t>(va>>32u));
    method(unsupportedWords,0x1f04,static_cast<uint32_t>(va+0xffff));
    method(unsupportedWords,0x1880,0u);
    method(unsupportedWords,0x0d74,0u);
    method(unsupportedWords,0x1618,2u);
    method(unsupportedWords,0x0d78,3u);
    auto d2=decodePushbuffer(unsupportedWords.data(),unsupportedWords.size());
    MaxwellBState state2;
    assert(d2.ok && state2.apply(d2).ok);
    MaxwellVulkanDrawDescriptionBuilder builder2(state2,buffers);
    std::vector<VulkanPipelineStateDescription> unsupported;
    assert(builder2.build(0,unsupported));
    assert(!unsupported[0].topologySupported);
    assert(!unsupported[0].readyForVulkanPipeline);
    assert(unsupported[0].status=="unsupportedTopology");

    // Instance-rate is explicitly decoded but withheld from pipeline readiness
    // until instance draw bounds and Vulkan divisor support are represented.
    std::vector<uint32_t> instanceWords;
    method(instanceWords,0x0000,kMaxwellBClassId);
    method(instanceWords,0x1160,(2u<<21u)|(7u<<27u));
    method(instanceWords,0x1c00,0x1010u);
    method(instanceWords,0x1c04,0u);
    method(instanceWords,0x1c08,static_cast<uint32_t>(va));
    method(instanceWords,0x1f00,static_cast<uint32_t>(va>>32u));
    method(instanceWords,0x1f04,static_cast<uint32_t>(va+0xffff));
    method(instanceWords,0x1880,1u);
    method(instanceWords,0x1c0c,2u);
    method(instanceWords,0x0d74,0u);
    method(instanceWords,0x1618,4u);
    method(instanceWords,0x0d78,3u);
    auto d3=decodePushbuffer(instanceWords.data(),instanceWords.size());
    MaxwellBState state3;
    assert(d3.ok && state3.apply(d3).ok);
    MaxwellVulkanDrawDescriptionBuilder builder3(state3,buffers);
    std::vector<VulkanPipelineStateDescription> instanceDescriptions;
    assert(builder3.build(0,instanceDescriptions));
    assert(instanceDescriptions[0].bindings[0].instanced);
    assert(instanceDescriptions[0].bindings[0].divisor==2);
    assert(!instanceDescriptions[0].instanceRateSupported);
    assert(!instanceDescriptions[0].readyForVulkanPipeline);
    assert(instanceDescriptions[0].status=="instanceRateNeedsDrawBoundsAndDivisorSupport");

    std::cout<<"Maxwell Vulkan draw-description tests: PASS\n";
}
