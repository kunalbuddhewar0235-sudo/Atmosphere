#include "vulkan_guest_draw_bridge.h"
#include <cassert>
#include <cstdint>
#include <limits>
#include <string>

namespace {
peanuts::maxwell::VulkanPipelineStateDescription validDescription() {
    peanuts::maxwell::VulkanPipelineStateDescription d{};
    d.readyForVulkanPipeline = true;
    d.rangesValidated = true;
    d.topologySupported = true;
    d.vertexFormatsSupported = true;
    d.instanceRateSupported = true;
    d.elementCount = 3;
    peanuts::maxwell::VertexBindingDescription a{};
    a.bufferId = 0; a.gpuAddress = 0x1000; a.requiredBytes = 36;
    peanuts::maxwell::VertexBindingDescription b{};
    b.bufferId = 1; b.gpuAddress = 0x2000; b.requiredBytes = 24;
    d.bindings = {a, b};
    d.indexed = true;
    d.indexElementBytes = 2;
    d.indexGpuAddress = 0x3000;
    d.indexRequiredBytes = 6;
    return d;
}
void expectInvalid(peanuts::maxwell::VulkanPipelineStateDescription d,
                   const char* expectedError) {
    std::string error;
    assert(!peanuts::vulkan::validateGuestDrawResourceDescription(d, error));
    assert(error == expectedError);
}
}

int main() {
    using peanuts::vulkan::validateGuestDrawResourceDescription;
    std::string error;
    auto d = validDescription();

    // Multiple independent vertex bindings and 16-bit/32-bit index ranges.
    assert(validateGuestDrawResourceDescription(d, error));
    auto draw32 = d;
    draw32.indexElementBytes = 4;
    draw32.indexRequiredBytes = 12;
    assert(validateGuestDrawResourceDescription(draw32, error));
    auto secondDraw = draw32;
    secondDraw.firstVertexOrIndex = 1;
    secondDraw.elementCount = 2;
    secondDraw.indexRequiredBytes = 12;
    assert(validateGuestDrawResourceDescription(secondDraw, error));

    auto duplicate = d;
    duplicate.bindings[1].bufferId = duplicate.bindings[0].bufferId;
    expectInvalid(duplicate, "duplicateGuestVertexBindingId");

    auto bindingId = d;
    bindingId.bindings[0].bufferId = 16;
    expectInvalid(bindingId, "guestVertexBindingIdOutOfRange");

    auto emptyVertexRange = d;
    emptyVertexRange.bindings[0].requiredBytes = 0;
    expectInvalid(emptyVertexRange, "invalidGuestVertexBindingRange");

    auto vertexOverflow = d;
    vertexOverflow.bindings[0].gpuAddress =
        std::numeric_limits<uint64_t>::max() - 4;
    vertexOverflow.bindings[0].requiredBytes = 8;
    expectInvalid(vertexOverflow, "invalidGuestVertexBindingRange");

    auto indexMisaligned = d;
    indexMisaligned.indexGpuAddress += 1;
    expectInvalid(indexMisaligned, "invalidGuestIndexBufferRange");

    auto indexTooShort = d;
    indexTooShort.indexElementBytes = 4;
    expectInvalid(indexTooShort, "invalidGuestIndexBufferRange");

    auto badIndexWidth = d;
    badIndexWidth.indexElementBytes = 3;
    expectInvalid(badIndexWidth, "invalidGuestIndexElementSize");

    auto indexOverflow = d;
    indexOverflow.indexGpuAddress = std::numeric_limits<uint64_t>::max() - 3;
    indexOverflow.indexRequiredBytes = 8;
    expectInvalid(indexOverflow, "invalidGuestIndexBufferRange");

    auto staleIndex = d;
    staleIndex.indexed = false;
    expectInvalid(staleIndex, "unexpectedGuestIndexRangeForNonIndexedDraw");

    auto nonIndexed = d;
    nonIndexed.indexed = false;
    nonIndexed.indexGpuAddress = 0;
    nonIndexed.indexRequiredBytes = 0;
    nonIndexed.indexElementBytes = 0;
    assert(validateGuestDrawResourceDescription(nonIndexed, error));

    auto nonIndexedOverflow = nonIndexed;
    nonIndexedOverflow.firstVertexOrIndex = std::numeric_limits<uint32_t>::max();
    nonIndexedOverflow.elementCount = 2;
    expectInvalid(nonIndexedOverflow, "nonIndexedDrawRangeOverflow");

    // The bridge rejects an out-of-mapping guest VA before attempting Vulkan
    // upload, and leaves caller-owned outputs untouched on failure.
    peanuts::runtime::GuestDrawRuntime runtime;
    assert(runtime.initialize(0x40000000, 0x1000, 4, 99, 0x4000, 0x4000, error));
    peanuts::vulkan::GuestBufferCache cache(VK_NULL_HANDLE, VK_NULL_HANDLE);
    auto outOfMapping = validDescription();
    outOfMapping.bindings[0].gpuAddress = runtime.mappedGpuVa() + 0x3ff0;
    outOfMapping.bindings[0].requiredBytes = 64;
    peanuts::vulkan::DrawRecordingResources resources{};
    resources.indexBufferSize = 123;
    std::vector<peanuts::gpu::GuestGpuBufferSnapshot> snapshots(1);
    snapshots[0].guestGpuVa = 0xabcdef;
    assert(!peanuts::vulkan::acquireGuestDrawResources(
        runtime, outOfMapping, cache, false, resources, snapshots, error));
    assert(error.find("guestVertexSnapshot:") == 0);
    assert(resources.indexBufferSize == 123);
    assert(snapshots.size() == 1 && snapshots[0].guestGpuVa == 0xabcdef);
    assert(cache.liveCount() == 0 && cache.retiredCount() == 0);

    // Bounded batch API validates its envelope and preserves caller output
    // transactionally when a draw cannot be resolved.
    std::vector<peanuts::maxwell::GuestDrawCandidate> emptyBatch;
    std::vector<peanuts::vulkan::AcquiredGuestDraw> batchOutput(1);
    batchOutput[0].subchannel = 9;
    assert(!peanuts::vulkan::acquireGuestDrawBatchResources(
        runtime, emptyBatch, cache, false, batchOutput, error));
    assert(error == "guestDrawBatchEmpty");
    assert(batchOutput.size() == 1 && batchOutput[0].subchannel == 9);

    std::vector<peanuts::maxwell::GuestDrawCandidate> oversizedBatch(
        peanuts::vulkan::kMaximumGuestDrawBatchSize + 1);
    assert(!peanuts::vulkan::acquireGuestDrawBatchResources(
        runtime, oversizedBatch, cache, false, batchOutput, error));
    assert(error == "guestDrawBatchTooLarge");
    assert(batchOutput.size() == 1 && batchOutput[0].subchannel == 9);

    peanuts::maxwell::GuestDrawCandidate rejectedDraw{};
    rejectedDraw.subchannel = 3;
    rejectedDraw.description = outOfMapping;
    std::vector<peanuts::maxwell::GuestDrawCandidate> oneDraw{rejectedDraw};
    assert(!peanuts::vulkan::acquireGuestDrawBatchResources(
        runtime, oneDraw, cache, false, batchOutput, error));
    assert(error.find("draw[0]: guestVertexSnapshot:") == 0);
    assert(batchOutput.size() == 1 && batchOutput[0].subchannel == 9);

    runtime.reset();

    return 0;
}
