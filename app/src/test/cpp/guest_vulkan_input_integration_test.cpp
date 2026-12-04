#include "guest_draw_runtime.h"
#include <cassert>
#include <cstdint>
#include <cstring>
#include <iostream>
#include <string>
#include <vector>

namespace {
void appendMethod(std::vector<uint32_t>& words, uint16_t method, uint32_t value) {
    // Method packet: incrementing method, subchannel 0, one payload word.
    words.push_back((3u << 29u) | (static_cast<uint32_t>(method) >> 2u));
    words.push_back(value);
}
void storeWord(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    assert(offset + sizeof(value) <= bytes.size());
    bytes[offset] = static_cast<uint8_t>(value);
    bytes[offset + 1] = static_cast<uint8_t>(value >> 8u);
    bytes[offset + 2] = static_cast<uint8_t>(value >> 16u);
    bytes[offset + 3] = static_cast<uint8_t>(value >> 24u);
}
} // namespace

int main() {
    using namespace peanuts;
    constexpr uint32_t memoryHandle = 91;
    constexpr size_t allocationSize = 0x10000;
    constexpr size_t mappingSize = 0x800;
    constexpr size_t commandOffset = 0x200;
    const float positions[9] = {
        0.0f, 0.82f, 0.0f,
        0.82f, -0.72f, 0.0f,
        -0.82f, -0.72f, 0.0f
    };
    const uint16_t indices[3] = {0, 1, 2};

    runtime::GuestDrawRuntime runtime;
    std::string error;
    assert(runtime.initialize(0x30000000, 0x1000, 16, memoryHandle,
                              allocationSize, mappingSize, error));
    const uint64_t base = runtime.mappedGpuVa();
    const uint64_t indexBase = base + 0x100;
    const uint64_t indexLimit = indexBase + sizeof(indices) + 1u;

    // Use the same register methods and payload encodings covered by the
    // existing Maxwell state/description tests, with addresses based on the
    // runtime's actual mapping rather than patching packet-header positions.
    std::vector<uint32_t> commands;
    appendMethod(commands, 0x0000, maxwell::kMaxwellBClassId);
    appendMethod(commands, 0x1160, (2u << 21u) | (7u << 27u)); // R32G32B32 float
    appendMethod(commands, 0x1c00, 0x100cu);                  // stream 0 enabled, stride 12
    appendMethod(commands, 0x1c04, static_cast<uint32_t>(base >> 32u));
    appendMethod(commands, 0x1c08, static_cast<uint32_t>(base));
    appendMethod(commands, 0x1f00, static_cast<uint32_t>((base + mappingSize - 1u) >> 32u)); // VertexArrayLimit high
    appendMethod(commands, 0x1f04, static_cast<uint32_t>(base + mappingSize - 1u)); // VertexArrayLimit low
    appendMethod(commands, 0x1880, 0u); // explicitly per-vertex (not per-instance)
    appendMethod(commands, 0x17c8, static_cast<uint32_t>(indexBase >> 32u));
    appendMethod(commands, 0x17cc, static_cast<uint32_t>(indexBase));
    appendMethod(commands, 0x17d0, static_cast<uint32_t>(indexLimit >> 32u));
    appendMethod(commands, 0x17d4, static_cast<uint32_t>(indexLimit));
    appendMethod(commands, 0x17d8, 1u); // 16-bit index elements
    appendMethod(commands, 0x17dc, 0u); // DrawElementsFirst
    appendMethod(commands, 0x1618, 4u); // VertexBeginGl: triangle list
    appendMethod(commands, 0x17e0, 3u); // DrawElementsCount
    assert(commands.size() * sizeof(uint32_t) <= mappingSize - commandOffset);

    std::vector<uint8_t> backing(allocationSize, 0);
    std::memcpy(backing.data(), positions, sizeof(positions));
    std::memcpy(backing.data() + 0x100, indices, sizeof(indices));
    for (size_t i = 0; i < commands.size(); ++i)
        storeWord(backing, commandOffset + i * sizeof(uint32_t), commands[i]);
    assert(runtime.writeAllocation(memoryHandle, 0, backing.data(), backing.size(), error));

    maxwell::GuestCommandProcessReport report{};
    assert(runtime.processPushbuffer(base + commandOffset, commands.size(), report));
    assert(report.ok && report.commandStateUpdated && report.drawValidationComplete);
    assert(report.drawCommands == 1 && report.readyDraws == 1);
    assert(report.rejectedDraws == 0 && report.draws.size() == 1);

    const auto& draw = report.draws.front().description;
    assert(draw.readyForVulkanPipeline && draw.indexed);
    assert(draw.elementCount == 3 && draw.indexElementBytes == 2);
    assert(draw.bindings.size() == 1 && draw.attributes.size() == 1);
    assert(draw.bindings.front().gpuAddress == base);
    assert(draw.bindings.front().requiredBytes == sizeof(positions));

    gpu::GuestGpuBufferSnapshot vertexSnapshot{};
    gpu::GuestGpuBufferSnapshot indexSnapshot{};
    assert(runtime.snapshot(base, sizeof(positions), vertexSnapshot, error));
    assert(runtime.snapshot(indexBase, sizeof(indices), indexSnapshot, error));
    assert(vertexSnapshot.bytes.size() == sizeof(positions));
    assert(indexSnapshot.bytes.size() == sizeof(indices));
    assert(std::memcmp(vertexSnapshot.bytes.data(), positions, sizeof(positions)) == 0);
    assert(std::memcmp(indexSnapshot.bytes.data(), indices, sizeof(indices)) == 0);
    assert(vertexSnapshot.memoryHandle == memoryHandle);
    assert(indexSnapshot.memoryHandle == memoryHandle);
    assert(vertexSnapshot.cacheKey != 0 && indexSnapshot.cacheKey != 0);

    // A malformed follow-up batch must not commit partial command state.
    const uint32_t truncatedHeader = (3u << 29u) | (0x1c00u >> 2u);
    std::vector<uint8_t> malformed(sizeof(truncatedHeader));
    storeWord(malformed, 0, truncatedHeader);
    assert(runtime.writeAllocation(memoryHandle, 0x700, malformed.data(), malformed.size(), error));
    maxwell::GuestCommandProcessReport rejected{};
    assert(!runtime.processPushbuffer(base + 0x700, 1, rejected));
    assert(!rejected.ok && !rejected.commandStateUpdated);

    runtime.reset();
    assert(!runtime.initialized());
    std::cout << "Guest runtime to Vulkan-input integration: PASS (mapped indexed draw, immutable buffer snapshots, transactional rejection)\\n";
    return 0;
}
