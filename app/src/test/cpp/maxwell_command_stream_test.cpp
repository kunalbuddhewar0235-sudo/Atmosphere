#include "maxwell_command_stream.h"
#include "maxwell_b_state.h"
#include "guest_gpu_memory.h"
#include "tegra_gpu_address_space.h"
#include "tegra_gpu_buffer_validation.h"
#include <cassert>
#include <cstdint>
#include <cstring>
#include <iostream>
#include <vector>

static uint32_t oneIncrement(uint8_t subchannel, uint16_t method) {
    return (5u << 29u) | (1u << 16u) | (static_cast<uint32_t>(subchannel) << 13u) |
           (static_cast<uint32_t>(method) >> 2u);
}
static void storeWord(std::vector<uint8_t>& bytes, size_t index, uint32_t value) {
    const size_t o = index * 4u;
    bytes[o] = static_cast<uint8_t>(value);
    bytes[o + 1] = static_cast<uint8_t>(value >> 8u);
    bytes[o + 2] = static_cast<uint8_t>(value >> 16u);
    bytes[o + 3] = static_cast<uint8_t>(value >> 24u);
}
int main() {
    peanuts::gpu::TegraGpuAddressSpace addressSpace;
    assert(addressSpace.addVaRegion(0x10000000, 0x1000, 4));
    std::vector<uint8_t> backing(0x4000, 0);
    storeWord(backing, 0, oneIncrement(0, 0x0000)); // SET_OBJECT
    storeWord(backing, 1, peanuts::maxwell::kMaxwellBClassId);
    storeWord(backing, 2, oneIncrement(0, 0x1c00)); // vertex stream A0
    storeWord(backing, 3, 12u | (1u << 12u));
    peanuts::gpu::GuestGpuMemory memory;
    const auto allocation = memory.mapAllocation(7, backing.data(), backing.size());
    assert(allocation.ok && allocation.generation != 0);
    assert(addressSpace.registerMemory(7, backing.size(), allocation.generation));
    uint64_t guestVa = 0;
    assert(addressSpace.allocateSpace(4, 0x1000, 0x1000, guestVa));
    assert(addressSpace.mapBufferAt(7, 0, 0x4000, guestVa));
    peanuts::gpu::TegraGpuBufferValidation validation(addressSpace, &memory);

    peanuts::maxwell::DecodeResult decoded;
    std::string error;
    assert(peanuts::maxwell::decodeMappedPushbuffer(
        validation, guestVa, 4, decoded, error));
    assert(decoded.ok && decoded.packets == 2 && decoded.writes.size() == 2);

    peanuts::maxwell::MaxwellBState state;
    const auto applied = state.apply(decoded);
    assert(applied.ok && applied.classBindings == 1 && applied.recognized == 2);
    assert(state.objectClass(0) == peanuts::maxwell::kMaxwellBClassId);
    assert(state.vertexStream(0, 0).enabled);
    assert(state.vertexStream(0, 0).stride == 12);

    // Reject a command list that extends beyond the mapped GPU VA range.
    assert(!peanuts::maxwell::decodeMappedPushbuffer(
        validation, guestVa + 0x3ff0, 8, decoded, error));
    assert(!error.empty());

    // Retain the exact resolved mapping before a same-VA replacement.
    peanuts::gpu::TegraGpuBufferValidation::ValidatedRange staleRange{};
    assert(validation.validateCommandList(guestVa, 4, staleRange));

    // Callers cannot raise the decoder's absolute input ceiling by passing a
    // larger per-call maxWords value.
    assert(!peanuts::maxwell::decodeMappedPushbuffer(
        validation, guestVa, 1048577u, decoded, error, 1048577u, 16));
    assert(error == "commandWordLimitExceeded");

    // Reject malformed packet data after it has been safely read.
    storeWord(backing, 0, (1u << 29u) | (2u << 16u) | (0x100u >> 2u));
    storeWord(backing, 1, 0x12345678u);
    assert(memory.unmapAllocation(7).ok);
    const auto replacement = memory.mapAllocation(7, backing.data(), backing.size());
    assert(replacement.ok && replacement.generation != allocation.generation);
    assert(addressSpace.unmapBuffer(guestVa));
    assert(addressSpace.unregisterMemory(7));
    assert(addressSpace.registerMemory(7, backing.size(), replacement.generation));
    assert(addressSpace.mapBufferAt(7, 0, backing.size(), guestVa));
    std::vector<uint8_t> staleBytes(4u * sizeof(uint32_t));
    assert(!validation.readResolvedMapping(
        staleRange.mapping, staleBytes.data(), staleBytes.size()));
    assert(!peanuts::maxwell::decodeMappedPushbuffer(
        validation, guestVa, 2, decoded, error));
    assert(error == "truncatedPayload");

    // Explicitly bound the decoder input before allocation.
    assert(!peanuts::maxwell::decodeMappedPushbuffer(
        validation, guestVa, 4, decoded, error, 3, 16));
    assert(error == "commandWordLimitExceeded");

    std::cout << "Maxwell mapped command-stream ingestion tests: PASS\n";
}
