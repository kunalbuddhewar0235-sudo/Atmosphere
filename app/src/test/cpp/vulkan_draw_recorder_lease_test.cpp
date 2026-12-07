#include "vulkan_draw_recorder.h"
#include <cassert>
#include <cstdint>
#include <vector>

namespace {
VkBuffer boundVertex = VK_NULL_HANDLE;
VkBuffer boundIndex = VK_NULL_HANDLE;
uint32_t drawCalls = 0;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdBindPipeline(VkCommandBuffer, VkPipelineBindPoint, VkPipeline) {}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdBindVertexBuffers(VkCommandBuffer, uint32_t, uint32_t,
                                                              const VkBuffer* buffers,
                                                              const VkDeviceSize*) {
    boundVertex = buffers[0];
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdBindIndexBuffer(VkCommandBuffer, VkBuffer buffer,
                                                            VkDeviceSize, VkIndexType) {
    boundIndex = buffer;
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
    const auto fakeBuffer = reinterpret_cast<VkBuffer>(static_cast<uintptr_t>(0x8701));
    const auto fakeCommand = reinterpret_cast<VkCommandBuffer>(static_cast<uintptr_t>(0x8702));
    const auto fakePipeline = reinterpret_cast<VkPipeline>(static_cast<uintptr_t>(0x8703));
    auto owned = std::make_shared<GuestBuffer>();
    owned->buffer = fakeBuffer;
    owned->size = 256;

    peanuts::maxwell::VulkanPipelineStateDescription description{};
    description.readyForVulkanPipeline = true;
    description.rangesValidated = true;
    description.topologySupported = true;
    description.vertexFormatsSupported = true;
    description.instanceRateSupported = true;
    description.elementCount = 3;
    peanuts::maxwell::VertexBindingDescription binding{};
    binding.bufferId = 0;
    binding.requiredBytes = 64;
    description.bindings.push_back(binding);

    DrawRecordingResources resources{};
    BoundVertexBuffer vertex{};
    vertex.bufferId = 0;
    vertex.size = 256;
    vertex.lease = owned;
    resources.vertexBuffers.push_back(vertex);

    DrawRecordingReport report{};
    assert(recordValidatedDraw(fakeCommand, fakePipeline, description, resources, report));
    assert(report.recorded);
    assert(boundVertex == fakeBuffer);
    assert(report.retainedBufferLeases.size() == 1);
    assert(report.retainedBufferLeases[0].get() == owned.get());

    // The report is the submission owner: dropping input resources must not
    // invalidate the exact Vulkan buffer revision before its fence completes.
    resources.vertexBuffers.clear();
    owned.reset();
    assert(report.retainedBufferLeases[0]);
    assert(report.retainedBufferLeases[0]->buffer == fakeBuffer);

    // A cache submission serial is attached to each retained revision by the
    // caller after queue submission; the report must be kept until fence wait.
    assert(drawCalls == 1);
    report.retainedBufferLeases.clear();
    return 0;
}
