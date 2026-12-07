#include "vulkan_guest_draw_bridge.h"
#include <cassert>
#include <cstdint>
#include <limits>
#include <string>

using peanuts::maxwell::VulkanPipelineStateDescription;
using peanuts::maxwell::VertexBindingDescription;
using peanuts::vulkan::validateGuestDrawResourceDescription;

namespace {
VulkanPipelineStateDescription baseDescription() {
    VulkanPipelineStateDescription d{};
    d.readyForVulkanPipeline = true;
    d.rangesValidated = true;
    d.topologySupported = true;
    d.vertexFormatsSupported = true;
    d.instanceRateSupported = true;
    d.elementCount = 3;
    VertexBindingDescription a{};
    a.bufferId = 0;
    a.gpuAddress = 0x1000;
    a.requiredBytes = 36;
    d.bindings.push_back(a);
    VertexBindingDescription b{};
    b.bufferId = 1;
    b.gpuAddress = 0x2000;
    b.requiredBytes = 12;
    d.bindings.push_back(b);
    return d;
}
bool accepts(const VulkanPipelineStateDescription& d) {
    std::string error;
    return validateGuestDrawResourceDescription(d, error);
}
}
int main() {
    auto nonIndexed = baseDescription();
    assert(accepts(nonIndexed));

    auto index16 = baseDescription();
    index16.indexed = true;
    index16.firstVertexOrIndex = 1;
    index16.indexElementBytes = 2;
    index16.indexGpuAddress = 0x3000;
    index16.indexRequiredBytes = 8;
    assert(accepts(index16));

    auto index32 = index16;
    index32.indexElementBytes = 4;
    index32.indexRequiredBytes = 16;
    assert(accepts(index32));

    auto zeroBasedIndexVa = index16;
    zeroBasedIndexVa.firstVertexOrIndex = 0;
    zeroBasedIndexVa.indexGpuAddress = 0;
    zeroBasedIndexVa.indexRequiredBytes = 6;
    assert(accepts(zeroBasedIndexVa));

    auto notReady = baseDescription();
    notReady.readyForVulkanPipeline = false;
    assert(!accepts(notReady));
    auto noRangeProof = baseDescription();
    noRangeProof.rangesValidated = false;
    assert(!accepts(noRangeProof));
    auto noBindings = baseDescription();
    noBindings.bindings.clear();
    assert(!accepts(noBindings));
    auto zeroCount = baseDescription();
    zeroCount.elementCount = 0;
    assert(!accepts(zeroCount));

    auto duplicateId = baseDescription();
    duplicateId.bindings[1].bufferId = duplicateId.bindings[0].bufferId;
    assert(!accepts(duplicateId));
    auto invalidId = baseDescription();
    invalidId.bindings[0].bufferId = 16;
    assert(!accepts(invalidId));
    auto vertexOverflow = baseDescription();
    vertexOverflow.bindings[0].gpuAddress = std::numeric_limits<uint64_t>::max() - 4;
    vertexOverflow.bindings[0].requiredBytes = 8;
    assert(!accepts(vertexOverflow));
    auto vertexEmpty = baseDescription();
    vertexEmpty.bindings[0].requiredBytes = 0;
    assert(!accepts(vertexEmpty));
    auto tooManyBindings = baseDescription();
    for (uint8_t i = 2; i < 17; ++i) {
        auto binding = tooManyBindings.bindings[0];
        binding.bufferId = i;
        tooManyBindings.bindings.push_back(binding);
    }
    assert(!accepts(tooManyBindings));

    auto indexNoSize = index16;
    indexNoSize.indexElementBytes = 0;
    assert(!accepts(indexNoSize));
    auto indexInvalidSize = index16;
    indexInvalidSize.indexElementBytes = 3;
    assert(!accepts(indexInvalidSize));
    auto indexMisaligned = index16;
    indexMisaligned.indexGpuAddress = 0x3001;
    assert(!accepts(indexMisaligned));
    auto indexTooShort = index16;
    indexTooShort.indexRequiredBytes = 6;
    assert(!accepts(indexTooShort));
    auto indexOverflow = index16;
    indexOverflow.indexGpuAddress = std::numeric_limits<uint64_t>::max() - 3;
    indexOverflow.indexRequiredBytes = 8;
    assert(!accepts(indexOverflow));
    auto unexpectedIndex = baseDescription();
    unexpectedIndex.indexGpuAddress = 0x3000;
    assert(!accepts(unexpectedIndex));

    std::string error;
    auto invalid = index16;
    invalid.bindings[0].requiredBytes = 0;
    assert(!validateGuestDrawResourceDescription(invalid, error));
    assert(error == "invalidGuestVertexBindingRange");
    return 0;
}
