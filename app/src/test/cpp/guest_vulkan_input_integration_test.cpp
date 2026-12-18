#include "guest_draw_runtime.h"
#include "vulkan_guest_draw_submission.h"
#include <cassert>
#include <cstdint>
#include <cstring>
#include <iostream>
#include <string>
#include <vector>

#include <unordered_map>

namespace {
uintptr_t g_nextMockHandle = 0x9100;
uint32_t g_mockDrawCalls = 0;
uint32_t g_mockVertexBindCalls = 0;
std::vector<uint8_t> g_mockMappedMemory(4096, 0);

template <typename T>
T mockHandle(uintptr_t value) {
    return reinterpret_cast<T>(value);
}
}

extern "C" VKAPI_ATTR VkResult VKAPI_CALL vkCreateBuffer(
    VkDevice, const VkBufferCreateInfo*, const VkAllocationCallbacks*,
    VkBuffer* output) {
    *output = mockHandle<VkBuffer>(g_nextMockHandle++);
    return VK_SUCCESS;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkGetPhysicalDeviceMemoryProperties(
    VkPhysicalDevice, VkPhysicalDeviceMemoryProperties* properties) {
    *properties = {};
    properties->memoryTypeCount = 1;
    properties->memoryTypes[0].propertyFlags =
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkGetBufferMemoryRequirements(
    VkDevice, VkBuffer, VkMemoryRequirements* requirements) {
    *requirements = {};
    requirements->size = g_mockMappedMemory.size();
    requirements->alignment = 4;
    requirements->memoryTypeBits = 1;
}
extern "C" VKAPI_ATTR VkResult VKAPI_CALL vkAllocateMemory(
    VkDevice, const VkMemoryAllocateInfo*, const VkAllocationCallbacks*,
    VkDeviceMemory* output) {
    *output = mockHandle<VkDeviceMemory>(g_nextMockHandle++);
    return VK_SUCCESS;
}
extern "C" VKAPI_ATTR VkResult VKAPI_CALL vkBindBufferMemory(
    VkDevice, VkBuffer, VkDeviceMemory, VkDeviceSize) {
    return VK_SUCCESS;
}
extern "C" VKAPI_ATTR VkResult VKAPI_CALL vkMapMemory(
    VkDevice, VkDeviceMemory, VkDeviceSize, VkDeviceSize,
    VkMemoryMapFlags, void** output) {
    *output = g_mockMappedMemory.data();
    return VK_SUCCESS;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkUnmapMemory(VkDevice, VkDeviceMemory) {}
extern "C" VKAPI_ATTR void VKAPI_CALL vkDestroyBuffer(
    VkDevice, VkBuffer, const VkAllocationCallbacks*) {}
extern "C" VKAPI_ATTR void VKAPI_CALL vkFreeMemory(
    VkDevice, VkDeviceMemory, const VkAllocationCallbacks*) {}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdBindPipeline(
    VkCommandBuffer, VkPipelineBindPoint, VkPipeline) {}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdBindVertexBuffers(
    VkCommandBuffer, uint32_t, uint32_t count, const VkBuffer*,
    const VkDeviceSize*) {
    g_mockVertexBindCalls += count;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdBindIndexBuffer(
    VkCommandBuffer, VkBuffer, VkDeviceSize, VkIndexType) {}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdDraw(
    VkCommandBuffer, uint32_t, uint32_t, uint32_t, uint32_t) {
    ++g_mockDrawCalls;
}
extern "C" VKAPI_ATTR void VKAPI_CALL vkCmdDrawIndexed(
    VkCommandBuffer, uint32_t, uint32_t, uint32_t, int32_t, uint32_t) {
    ++g_mockDrawCalls;
}

namespace {
void appendMethod(std::vector<uint32_t>& words, uint16_t method, uint32_t value) {
    words.push_back((5u << 29u) | (1u << 16u) | (static_cast<uint32_t>(method) >> 2u));
    words.push_back(value);
}
void storeWord(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    assert(offset + sizeof(value) <= bytes.size());
    bytes[offset] = static_cast<uint8_t>(value);
    bytes[offset + 1] = static_cast<uint8_t>(value >> 8u);
    bytes[offset + 2] = static_cast<uint8_t>(value >> 16u);
    bytes[offset + 3] = static_cast<uint8_t>(value >> 24u);
}
}

int main() {
    using namespace peanuts;
    constexpr uint32_t memoryHandle = 91;
    constexpr size_t allocationSize = 0x10000;
    constexpr size_t mappingSize = 0x800;
    constexpr size_t commandOffset = 0x300;
    const float positions[9] = {
        0.0f, 0.82f, 0.0f,
        0.82f, -0.72f, 0.0f,
        -0.82f, -0.72f, 0.0f
    };
    const float stream1Values[3] = {0.25f, 0.5f, 0.75f};
    const uint16_t indices16[3] = {0, 1, 2};
    const uint32_t indices32[3] = {0, 1, 2};

    runtime::GuestDrawRuntime runtime;
    std::string error;
    assert(runtime.initialize(0x30000000, 0x1000, 16, memoryHandle,
                              allocationSize, mappingSize, error));
    const uint64_t base = runtime.mappedGpuVa();
    const uint64_t stream1Base = base + 0x80;
    const uint64_t index16Base = base + 0x100;
    const uint64_t index32Base = base + 0x120;
    const uint64_t commandBase = base + commandOffset;

    std::vector<uint32_t> commands;
    appendMethod(commands, 0x0000, maxwell::kMaxwellBClassId);
    // Attribute 0: stream 0, R32G32B32 float.
    appendMethod(commands, 0x1160, (2u << 21u) | (7u << 27u));
    // Attribute 1: stream 1, R32 float.
    appendMethod(commands, 0x1164, 1u | (0x12u << 21u) | (7u << 27u));

    // Stream 0: 12-byte stride, vertex positions.
    appendMethod(commands, 0x1c00, 0x100cu);
    appendMethod(commands, 0x1c04, static_cast<uint32_t>(base >> 32u));
    appendMethod(commands, 0x1c08, static_cast<uint32_t>(base));
    appendMethod(commands, 0x1f00, static_cast<uint32_t>((base + mappingSize - 1u) >> 32u));
    appendMethod(commands, 0x1f04, static_cast<uint32_t>(base + mappingSize - 1u));
    appendMethod(commands, 0x1880, 0u);

    // Stream 1: 4-byte stride, a second independently mapped vertex stream.
    appendMethod(commands, 0x1c10, 0x1004u);
    appendMethod(commands, 0x1c14, static_cast<uint32_t>(stream1Base >> 32u));
    appendMethod(commands, 0x1c18, static_cast<uint32_t>(stream1Base));
    appendMethod(commands, 0x1f08, static_cast<uint32_t>((stream1Base + mappingSize - 1u) >> 32u));
    appendMethod(commands, 0x1f0c, static_cast<uint32_t>(stream1Base + mappingSize - 1u));
    appendMethod(commands, 0x1884, 0u);

    // First draw uses a 16-bit index allocation.
    appendMethod(commands, 0x17c8, static_cast<uint32_t>(index16Base >> 32u));
    appendMethod(commands, 0x17cc, static_cast<uint32_t>(index16Base));
    appendMethod(commands, 0x17d0, static_cast<uint32_t>((index16Base + sizeof(indices16) + 1u) >> 32u));
    appendMethod(commands, 0x17d4, static_cast<uint32_t>(index16Base + sizeof(indices16) + 1u));
    appendMethod(commands, 0x17d8, 1u);
    appendMethod(commands, 0x17dc, 0u);
    appendMethod(commands, 0x1618, 4u);
    appendMethod(commands, 0x17e0, 3u);

    // Second draw changes the index mapping and element width to 32-bit.
    // The first draw must retain its original address/limit/width snapshot.
    appendMethod(commands, 0x17c8, static_cast<uint32_t>(index32Base >> 32u));
    appendMethod(commands, 0x17cc, static_cast<uint32_t>(index32Base));
    appendMethod(commands, 0x17d0, static_cast<uint32_t>((index32Base + sizeof(indices32) + 1u) >> 32u));
    appendMethod(commands, 0x17d4, static_cast<uint32_t>(index32Base + sizeof(indices32) + 1u));
    appendMethod(commands, 0x17d8, 2u);
    appendMethod(commands, 0x17dc, 1u); // Exercise non-zero firstIndex prefix.
    appendMethod(commands, 0x1618, 4u);
    appendMethod(commands, 0x17e0, 2u);
    assert(commands.size() * sizeof(uint32_t) <= mappingSize - commandOffset);

    std::vector<uint8_t> backing(allocationSize, 0);
    std::memcpy(backing.data(), positions, sizeof(positions));
    std::memcpy(backing.data() + 0x80, stream1Values, sizeof(stream1Values));
    std::memcpy(backing.data() + 0x100, indices16, sizeof(indices16));
    std::memcpy(backing.data() + 0x120, indices32, sizeof(indices32));
    for (size_t i = 0; i < commands.size(); ++i)
        storeWord(backing, commandOffset + i * sizeof(uint32_t), commands[i]);
    assert(runtime.writeAllocation(memoryHandle, 0, backing.data(), backing.size(), error));

    vulkan::GuestBufferCache bufferCache(
        mockHandle<VkPhysicalDevice>(0x9101),
        mockHandle<VkDevice>(0x9102));
    vulkan::GuestPushbufferSubmissionReport submission{};
    std::string submissionError;
    size_t pipelineResolutions = 0;
    const auto resolvePipeline =
        [&pipelineResolutions](const maxwell::VulkanPipelineStateDescription& draw,
                               VkPipeline& pipeline, std::string& pipelineError) {
            if (!draw.readyForVulkanPipeline || draw.compatibilityKey == 0) {
                pipelineError = "invalidPipelineCompatibilityDescription";
                return false;
            }
            pipeline = mockHandle<VkPipeline>(0x9200 + ++pipelineResolutions);
            return true;
        };
    assert(vulkan::recordGuestPushbufferDraws(
        runtime, commandBase, commands.size(), bufferCache,
        mockHandle<VkCommandBuffer>(0x9103), resolvePipeline, false,
        submission, submissionError));
    assert(submissionError.empty());
    assert(submission.complete && submission.recordedDraws == 2);
    assert(!submission.commandBufferMayContainPartialCommands);
    assert(submission.graphicsBatchValidated);
    assert(submission.graphicsBatchPacketCount == 2);
    assert(submission.graphicsBatchBytes > 24u + 2u * 16u);
    assert(submission.graphicsBatchSequence != 0);
    assert(submission.draws.size() == 2 && pipelineResolutions == 2);
    assert(g_mockDrawCalls == 2 && g_mockVertexBindCalls == 4);
    for (const auto& recorded : submission.draws) {
        assert(recorded.recorded && recorded.retainedBufferLeases.size() == 3);
    }
    const auto& report = submission.command;
    assert(report.ok && report.commandStateUpdated && report.drawValidationComplete);
    assert(report.drawCommands == 2 && report.readyDraws == 2);
    assert(report.rejectedDraws == 0 && report.draws.size() == 2);

    const auto& draw16 = report.draws[0].description;
    const auto& draw32 = report.draws[1].description;
    for (const auto* draw : {&draw16, &draw32}) {
        assert(draw->readyForVulkanPipeline && draw->indexed);
        assert(draw->elementCount == (draw == &draw16 ? 3u : 2u));
        assert(draw->bindings.size() == 2 && draw->attributes.size() == 2);
        assert(draw->bindings[0].bufferId == 0 && draw->bindings[1].bufferId == 1);
        assert(draw->bindings[0].gpuAddress == base);
        assert(draw->bindings[0].requiredBytes == sizeof(positions));
        assert(draw->bindings[1].gpuAddress == stream1Base);
        assert(draw->bindings[1].requiredBytes == sizeof(stream1Values));
    }
    assert(draw16.indexElementBytes == 2);
    assert(draw16.indexGpuAddress == index16Base);
    assert(draw16.indexRequiredBytes == sizeof(indices16));
    assert(draw32.firstVertexOrIndex == 1);
    assert(draw32.indexElementBytes == 4);
    assert(draw32.indexGpuAddress == index32Base);
    assert(draw32.indexRequiredBytes == sizeof(indices32));

    // End-to-end contract gate: guest pushbuffer writes must produce draw
    // descriptions accepted by the Vulkan resource bridge before any backend
    // upload or submission is attempted.
    std::string bridgeError;
    assert(vulkan::validateGuestDrawResourceDescription(draw16, bridgeError));
    assert(bridgeError.empty());
    assert(vulkan::validateGuestDrawResourceDescription(draw32, bridgeError));
    assert(bridgeError.empty());
    auto invalidBridgeDraw = draw16;
    invalidBridgeDraw.bindings[0].requiredBytes = 0;
    assert(!vulkan::validateGuestDrawResourceDescription(invalidBridgeDraw, bridgeError));
    assert(bridgeError == "invalidGuestVertexBindingRange");

    gpu::GuestGpuBufferSnapshot vertex0{}, vertex1{}, index16{}, index32{};
    assert(runtime.snapshot(base, sizeof(positions), vertex0, error));
    assert(runtime.snapshot(stream1Base, sizeof(stream1Values), vertex1, error));
    assert(runtime.snapshot(index16Base, sizeof(indices16), index16, error));
    assert(runtime.snapshot(index32Base, sizeof(indices32), index32, error));
    assert(std::memcmp(vertex0.bytes.data(), positions, sizeof(positions)) == 0);
    assert(std::memcmp(vertex1.bytes.data(), stream1Values, sizeof(stream1Values)) == 0);
    assert(std::memcmp(index16.bytes.data(), indices16, sizeof(indices16)) == 0);
    assert(std::memcmp(index32.bytes.data(), indices32, sizeof(indices32)) == 0);

    // A malformed follow-up packet must not commit partial command state.
    const uint32_t truncatedHeader = (5u << 29u) | (1u << 16u) | (0x1c00u >> 2u);
    std::vector<uint8_t> malformed(sizeof(truncatedHeader));
    storeWord(malformed, 0, truncatedHeader);
    assert(runtime.writeAllocation(memoryHandle, 0x700, malformed.data(), malformed.size(), error));
    maxwell::GuestCommandProcessReport rejected{};
    assert(!runtime.processPushbuffer(base + 0x700, 1, rejected));
    assert(!rejected.ok && !rejected.commandStateUpdated);

    runtime.reset();
    assert(!runtime.initialized());
    std::cout << "Guest runtime to Vulkan-input integration: PASS (two vertex streams, sequential 16/32-bit indexed draws, captured per-draw index mapping, bounded snapshots, transactional rejection)\n";
    return 0;
}
