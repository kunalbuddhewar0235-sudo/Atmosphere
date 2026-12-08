#include "vulkan_draw_recorder.h"
#include <cassert>
#include <cstdint>
#include <vector>

namespace {
struct VertexBind { uint32_t first; VkBuffer buffer; };
std::vector<VertexBind> vertexBinds;
VkBuffer boundIndex = VK_NULL_HANDLE;
VkIndexType boundIndexType = VK_INDEX_TYPE_MAX_ENUM;
uint32_t drawCalls = 0;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdBindPipeline(VkCommandBuffer, VkPipelineBindPoint, VkPipeline) {}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdBindVertexBuffers(VkCommandBuffer, uint32_t first, uint32_t count,
                                                              const VkBuffer* buffers,
                                                              const VkDeviceSize*) {
    assert(count == 1);
    vertexBinds.push_back({first, buffers[0]});
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdBindIndexBuffer(VkCommandBuffer, VkBuffer buffer,
                                                            VkDeviceSize, VkIndexType type) {
    boundIndex = buffer;
    boundIndexType = type;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdDraw(VkCommandBuffer, uint32_t, uint32_t, uint32_t, uint32_t) {
    ++drawCalls;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdDrawIndexed(VkCommandBuffer, uint32_t, uint32_t,
                                                        uint32_t, int32_t, uint32_t) {
    ++drawCalls;
}

int main() {
    using namespace peanuts::vulkan;
    const auto fakeBuffer0 = reinterpret_cast<VkBuffer>(static_cast<uintptr_t>(0x8701));
    const auto fakeBuffer1 = reinterpret_cast<VkBuffer>(static_cast<uintptr_t>(0x8704));
    const auto fakeIndex16 = reinterpret_cast<VkBuffer>(static_cast<uintptr_t>(0x8705));
    const auto fakeIndex32 = reinterpret_cast<VkBuffer>(static_cast<uintptr_t>(0x8706));
    const auto fakeCommand = reinterpret_cast<VkCommandBuffer>(static_cast<uintptr_t>(0x8702));
    const auto fakePipeline = reinterpret_cast<VkPipeline>(static_cast<uintptr_t>(0x8703));

    auto vertexRevision0 = std::make_shared<GuestBuffer>();
    vertexRevision0->buffer = fakeBuffer0;
    vertexRevision0->size = 256;
    auto vertexRevision1 = std::make_shared<GuestBuffer>();
    vertexRevision1->buffer = fakeBuffer1;
    vertexRevision1->size = 128;
    const auto fakeBufferRevision = reinterpret_cast<VkBuffer>(static_cast<uintptr_t>(0x8707));
    auto vertexRevisionReplacement = std::make_shared<GuestBuffer>();
    vertexRevisionReplacement->buffer = fakeBufferRevision;
    vertexRevisionReplacement->size = 256;
    auto indexRevision16 = std::make_shared<GuestBuffer>();
    indexRevision16->buffer = fakeIndex16;
    indexRevision16->size = 64;
    auto indexRevision32 = std::make_shared<GuestBuffer>();
    indexRevision32->buffer = fakeIndex32;
    indexRevision32->size = 64;

    peanuts::maxwell::VulkanPipelineStateDescription description{};
    description.readyForVulkanPipeline = true;
    description.rangesValidated = true;
    description.topologySupported = true;
    description.vertexFormatsSupported = true;
    description.instanceRateSupported = true;
    description.indexed = true;
    description.firstVertexOrIndex = 1;
    description.elementCount = 3;
    description.indexElementBytes = 2;
    for (uint8_t id = 0; id < 2; ++id) {
        peanuts::maxwell::VertexBindingDescription binding{};
        binding.bufferId = id;
        binding.requiredBytes = 64;
        description.bindings.push_back(binding);
    }

    DrawRecordingResources resources{};
    BoundVertexBuffer vertex0{};
    vertex0.bufferId = 0;
    vertex0.size = vertexRevision0->size;
    vertex0.lease = vertexRevision0;
    BoundVertexBuffer vertex1{};
    vertex1.bufferId = 1;
    vertex1.size = vertexRevision1->size;
    vertex1.lease = vertexRevision1;
    resources.vertexBuffers = {vertex0, vertex1};
    resources.indexBufferSize = indexRevision16->size;
    resources.indexBufferLease = indexRevision16;

    // Multi-binding, 16-bit indexed draw: all exact revisions are retained.
    DrawRecordingReport report16{};
    assert(recordValidatedDraw(fakeCommand, fakePipeline, description, resources, report16));
    assert(report16.recorded && report16.indexed && report16.vertexBindingCount == 2);
    assert(vertexBinds.size() == 2);
    assert(vertexBinds[0].first == 0 && vertexBinds[0].buffer == fakeBuffer0);
    assert(vertexBinds[1].first == 1 && vertexBinds[1].buffer == fakeBuffer1);
    assert(boundIndex == fakeIndex16 && boundIndexType == VK_INDEX_TYPE_UINT16);
    assert(report16.retainedBufferLeases.size() == 3);
    assert(report16.retainedBufferLeases.capacity() >= 3);

    // A second sequential submission uses a replacement 32-bit index revision.
    auto description32 = description;
    description32.firstVertexOrIndex = 1;
    description32.elementCount = 2;
    description32.indexElementBytes = 4;
    resources.vertexBuffers[0].lease = vertexRevisionReplacement;
    resources.vertexBuffers[0].size = vertexRevisionReplacement->size;
    resources.indexBufferSize = indexRevision32->size;
    resources.indexBufferLease = indexRevision32;
    DrawRecordingReport report32{};
    assert(recordValidatedDraw(fakeCommand, fakePipeline, description32, resources, report32));
    assert(boundIndex == fakeIndex32 && boundIndexType == VK_INDEX_TYPE_UINT32);
    assert(report32.retainedBufferLeases.size() == 3);
    assert(report32.retainedBufferLeases.capacity() >= 3);
    assert(report32.retainedBufferLeases[0]->buffer == fakeBufferRevision);
    assert(report32.retainedBufferLeases[1]->buffer == fakeBuffer1);
    assert(drawCalls == 2);

    // The reports own independent revisions until their respective fences.
    resources.vertexBuffers.clear();
    resources.indexBufferLease.reset();
    vertexRevision0.reset();
    vertexRevision1.reset();
    vertexRevisionReplacement.reset();
    indexRevision16.reset();
    indexRevision32.reset();
    assert(report16.retainedBufferLeases[0]->buffer == fakeBuffer0);
    assert(report16.retainedBufferLeases[1]->buffer == fakeBuffer1);
    assert(report16.retainedBufferLeases[2]->buffer == fakeIndex16);
    assert(report32.retainedBufferLeases[0]->buffer == fakeBufferRevision);
    assert(report32.retainedBufferLeases[2]->buffer == fakeIndex32);

    // Invalid actual binding sets and forged size metadata must be rejected
    // before issuing another Vulkan command.
    DrawRecordingResources duplicateResources{};
    BoundVertexBuffer duplicate0{};
    duplicate0.bufferId = 0;
    duplicate0.size = 256;
    duplicate0.lease = report16.retainedBufferLeases[0];
    BoundVertexBuffer duplicate1 = duplicate0;
    duplicateResources.vertexBuffers = {duplicate0, duplicate1};
    duplicateResources.indexBufferSize = 64;
    duplicateResources.indexBufferLease = report16.retainedBufferLeases[2];
    DrawRecordingReport rejected{};
    assert(!recordValidatedDraw(fakeCommand, fakePipeline, description, duplicateResources, rejected));
    assert(rejected.error == "duplicateVertexBufferBinding");
    assert(drawCalls == 2);

    DrawRecordingResources forgedResources = resources;
    forgedResources.vertexBuffers = {duplicate0, duplicate1};
    forgedResources.vertexBuffers[1].bufferId = 1;
    forgedResources.vertexBuffers[1].lease = report16.retainedBufferLeases[1];
    forgedResources.vertexBuffers[1].size = 4096;
    forgedResources.indexBufferSize = 64;
    forgedResources.indexBufferLease = report16.retainedBufferLeases[2];
    assert(!recordValidatedDraw(fakeCommand, fakePipeline, description, forgedResources, rejected));
    assert(rejected.error == "vertexBufferDrawRangeOutOfBounds");
    assert(drawCalls == 2);

    // A draw whose index span exceeds the actual index buffer must be rejected.
    auto outOfBounds = description32;
    outOfBounds.firstVertexOrIndex = 100;
    DrawRecordingResources indexBoundsResources{};
    indexBoundsResources.vertexBuffers = {duplicate0, duplicate1};
    indexBoundsResources.vertexBuffers[1].bufferId = 1;
    indexBoundsResources.vertexBuffers[1].lease = report16.retainedBufferLeases[1];
    indexBoundsResources.vertexBuffers[1].size = report16.retainedBufferLeases[1]->size;
    indexBoundsResources.indexBufferSize = 64;
    indexBoundsResources.indexBufferLease = report32.retainedBufferLeases[2];
    assert(!recordValidatedDraw(fakeCommand, fakePipeline, outOfBounds, indexBoundsResources, rejected));
    assert(rejected.error == "indexBufferDrawRangeOutOfBounds");
    assert(drawCalls == 2);

    // Fence/report release is explicit and independent per submission.
    report16.retainedBufferLeases.clear();
    assert(report32.retainedBufferLeases[0]);
    report32.retainedBufferLeases.clear();
    return 0;
}
