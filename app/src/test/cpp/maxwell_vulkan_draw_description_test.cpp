#include "maxwell_vulkan_draw_description.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>
using namespace peanuts::maxwell;
using peanuts::gpu::TegraGpuAddressSpace;
using peanuts::gpu::TegraGpuBufferValidation;

static void method(std::vector<uint32_t>& words, uint16_t m, uint32_t v) {
    words.push_back((3u << 29u) | (m >> 2u)); words.push_back(v);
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

    TegraGpuAddressSpace as;
    assert(as.addVaRegion(0x10000000,0x1000,16));
    assert(as.registerMemory(21,0x10000));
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
    method(words,0x1214,(4u<<28u)|(3u<<16u));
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
    assert(descriptions[0].vertexFormatsStructurallyValid);
    assert(descriptions[0].rangesValidated);
    assert(descriptions[0].inputDescriptionStructurallyValid);
    assert(descriptions[0].attributes.size()==1);
    assert(descriptions[0].attributes[0].byteWidth==12);
    assert(descriptions[0].bindings.size()==1);

    // A valid Maxwell line-loop code is not silently coerced to a Vulkan topology.
    std::vector<uint32_t> unsupportedWords;
    method(unsupportedWords,0x0000,kMaxwellBClassId);
    method(unsupportedWords,0x1160,(2u<<21u)|(7u<<27u));
    method(unsupportedWords,0x1c00,0x1010u);
    method(unsupportedWords,0x1c04,0u);
    method(unsupportedWords,0x1c08,static_cast<uint32_t>(va));
    method(unsupportedWords,0x1214,(2u<<28u)|(3u<<16u));
    auto d2=decodePushbuffer(unsupportedWords.data(),unsupportedWords.size());
    MaxwellBState state2;
    assert(d2.ok && state2.apply(d2).ok);
    MaxwellVulkanDrawDescriptionBuilder builder2(state2,buffers);
    std::vector<VulkanPipelineStateDescription> unsupported;
    assert(builder2.build(0,unsupported));
    assert(!unsupported[0].topologySupported);
    assert(!unsupported[0].inputDescriptionStructurallyValid);
    assert(unsupported[0].status=="unsupportedTopology");

    std::cout<<"Maxwell Vulkan draw-description tests: PASS\n";
}
