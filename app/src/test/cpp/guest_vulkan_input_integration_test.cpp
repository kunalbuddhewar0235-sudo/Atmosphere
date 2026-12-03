#include "guest_draw_runtime.h"
#include <cassert>
#include <cstdint>
#include <cstring>
#include <iostream>
#include <string>
#include <vector>

namespace {
void appendMethod(std::vector<uint32_t>& words, uint16_t method, uint32_t value) {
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

    // This is the same supported mapped Maxwell B-state/draw subset used by
    // the Android Vulkan fixture. Address operands are patched after mapping.
    std::vector<uint32_t> commands;
    appendMethod(commands, 0x0000, maxwell::kMaxwellBClassId);
    appendMethod(commands, 0x1160, (2u << 21u) | (7u << 27u));
    appendMethod(commands, 0x1c00, 12u | (1u << 12u));
    appendMethod(commands, 0x1c04, 0u);
    appendMethod(commands, 0x1c08, 0u);
    appendMethod(commands, 0x17c8, 0u);
    appendMethod(commands, 0x17cc, 0x100u);
    appendMethod(commands, 0x17d0, 0u);
    appendMethod(commands, 0x17d4, 0x1ffu);
    appendMethod(commands, 0x17d8, 1u);
    appendMethod(commands, 0x17e8, (4u << 28u) | (3u << 16u));
    assert(commands.size() * sizeof(uint32_t) <= mappingSize - commandOffset);

    runtime::GuestDrawRuntime runtime;
    std::string error;
    assert(runtime.initialize(0x30000000, 0x1000, 16, memoryHandle,
                              allocationSize, mappingSize, error));
    const uint64_t base = runtime.mappedGpuVa();

    std::vector<uint8_t> backing(allocationSize, 0);
    std::memcpy(backing.data(), positions, sizeof(positions));
    std::memcpy(backing.data() + 0x100, indices, sizeof(indices));
    for (size_t i = 0; i < commands.size(); ++i) {
        uint32_t word = commands[i];
        if (i == 5) word = static_cast<uint32_t>(base);
        else if (i == 7) word = static_cast<uint32_t>(base + 0x100);
        else if (i == 9) word = static_cast<uint32_t>(base + 0x1ff);
        storeWord(backing, commandOffset + i * sizeof(uint32_t), word);
    }
    assert(runtime.writeAllocation(memoryHandle, 0, backing.data(), backing.size(), error));

    maxwell::GuestCommandProcessReport report{};
    assert(runtime.processPushbuffer(base + commandOffset, commands.size(), report));
    assert(report.ok && report.commandStateUpdated && report.drawValidationComplete);
    assert(report.drawCommands == 1 && report.readyDraws == 1);
    assert(report.rejectedDraws == 0 && report.draws.size() == 1);

    const auto& draw = report.draws.front().description;
    assert(draw.readyForVulkanPipeline && draw.indexed);
    assert(draw.elementCount == 3);
    assert(draw.bindings.size() == 1 && draw.attributes.size() == 1);
    assert(draw.bindings.front().gpuAddress == base);
    assert(draw.bindings.front().requiredBytes >= sizeof(positions));

    gpu::GuestGpuBufferSnapshot vertexSnapshot{};
    gpu::GuestGpuBufferSnapshot indexSnapshot{};
    assert(runtime.snapshot(base, sizeof(positions), vertexSnapshot, error));
    assert(runtime.snapshot(base + 0x100, sizeof(indices), indexSnapshot, error));
    assert(vertexSnapshot.bytes.size() == sizeof(positions));
    assert(indexSnapshot.bytes.size() == sizeof(indices));
    assert(std::memcmp(vertexSnapshot.bytes.data(), positions, sizeof(positions)) == 0);
    assert(std::memcmp(indexSnapshot.bytes.data(), indices, sizeof(indices)) == 0);
    assert(vertexSnapshot.memoryHandle == memoryHandle);
    assert(indexSnapshot.memoryHandle == memoryHandle);
    assert(vertexSnapshot.cacheKey != 0 && indexSnapshot.cacheKey != 0);

    // A malformed follow-up batch must not erase the accepted draw state.
    const uint32_t truncatedHeader = (3u << 29u) | (0x1c00u >> 2u);
    std::vector<uint8_t> malformed(sizeof(truncatedHeader));
    storeWord(malformed, 0, truncatedHeader);
    assert(runtime.writeAllocation(memoryHandle, 0x700, malformed.data(), malformed.size(), error));
    maxwell::GuestCommandProcessReport rejected{};
    assert(!runtime.processPushbuffer(base + 0x700, 1, rejected));
    assert(!rejected.ok && !rejected.commandStateUpdated);

    runtime.reset();
    assert(!runtime.initialized());
    std::cout << "Guest runtime to Vulkan-input integration: PASS (mapped commands, validated indexed draw, immutable buffer snapshots, transactional rejection)\\n";
    return 0;
}
