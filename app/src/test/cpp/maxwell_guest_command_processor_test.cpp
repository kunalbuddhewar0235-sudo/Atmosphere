#include "maxwell_guest_command_processor.h"
#include "guest_gpu_memory.h"
#include "tegra_gpu_address_space.h"
#include "tegra_gpu_buffer_validation.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>

using namespace peanuts::maxwell;

static uint32_t methodHeader(uint8_t subchannel, uint16_t method) {
    return (3u << 29u) | (static_cast<uint32_t>(subchannel) << 13u) |
           (static_cast<uint32_t>(method) >> 2u);
}

static void appendMethod(std::vector<uint32_t>& words, uint8_t subchannel,
                         uint16_t method, uint32_t value) {
    words.push_back(methodHeader(subchannel, method));
    words.push_back(value);
}

static void storeWord(std::vector<uint8_t>& bytes, size_t wordIndex, uint32_t value) {
    const size_t offset = wordIndex * sizeof(uint32_t);
    bytes[offset] = static_cast<uint8_t>(value);
    bytes[offset + 1] = static_cast<uint8_t>(value >> 8u);
    bytes[offset + 2] = static_cast<uint8_t>(value >> 16u);
    bytes[offset + 3] = static_cast<uint8_t>(value >> 24u);
}

int main() {
    peanuts::gpu::TegraGpuAddressSpace addressSpace;
    assert(addressSpace.addVaRegion(0x10000000, 0x1000, 4));
    assert(addressSpace.registerMemory(7, 0x4000));
    uint64_t guestVa = 0;
    assert(addressSpace.allocateSpace(4, 0x1000, 0x1000, guestVa));
    assert(addressSpace.mapBufferAt(7, 0, 0x4000, guestVa));

    // Batch 1 establishes object, vertex format and a mapped vertex stream.
    std::vector<uint32_t> setup;
    appendMethod(setup, 0, 0x0000, kMaxwellBClassId);
    appendMethod(setup, 0, 0x1160, (2u << 21u) | (7u << 27u));
    appendMethod(setup, 0, 0x1c00, 0x1010u); // enabled, 16-byte stride
    appendMethod(setup, 0, 0x1c04, 0u);      // address high
    appendMethod(setup, 0, 0x1c08, static_cast<uint32_t>(guestVa));
    appendMethod(setup, 0, 0x1f00, static_cast<uint32_t>((guestVa + 0xfffu) >> 32u)); // VertexArrayLimit high
    appendMethod(setup, 0, 0x1f04, static_cast<uint32_t>(guestVa + 0xfffu)); // VertexArrayLimit low

    // Batch 2 emits a draw using state retained from batch 1.
    std::vector<uint32_t> draw;
    appendMethod(draw, 0, 0x0d74, 0u); // DrawArraysFirst
    appendMethod(draw, 0, 0x1618, 4u); // VertexBeginGl: triangle list
    appendMethod(draw, 0, 0x0d78, 3u); // DrawArraysCount

    // A valid packet with an unsupported method must reject the whole batch.
    std::vector<uint32_t> unsupported;
    appendMethod(unsupported, 0, 0x2000, 0x12345678u);

    // A one-word packet header requiring a missing payload tests decode failure.
    const uint32_t truncatedHeader = methodHeader(0, 0x1c00);

    std::vector<uint8_t> backing(0x4000, 0);
    for (size_t i = 0; i < setup.size(); ++i) storeWord(backing, i, setup[i]);
    for (size_t i = 0; i < draw.size(); ++i) storeWord(backing, 14u + i, draw[i]);
    for (size_t i = 0; i < unsupported.size(); ++i) storeWord(backing, 20u + i, unsupported[i]);
    storeWord(backing, 22u, truncatedHeader);

    peanuts::gpu::GuestGpuMemory memory;
    assert(memory.mapAllocation(7, backing.data(), backing.size()).ok);
    peanuts::gpu::TegraGpuBufferValidation buffers(addressSpace, &memory);
    MaxwellGuestCommandProcessor processor(buffers);

    // Explicit limits are enforced before state can be advanced.
    MaxwellGuestCommandProcessor limitedProcessor(buffers);
    const auto limited = limitedProcessor.process(guestVa, setup.size(), setup.size() - 1u);
    assert(!limited.ok && limited.error == "commandWordLimitExceeded");
    assert(!limitedProcessor.state().objectClass(0));
    assert(limitedProcessor.state().writeCount() == 0);

    // The write budget is enforced before any command state is committed.
    MaxwellGuestCommandProcessor writeLimitedProcessor(buffers);
    const auto writeLimited = writeLimitedProcessor.process(
        guestVa, setup.size(), setup.size(), 0);
    assert(!writeLimited.ok);
    assert(!writeLimited.commandStateUpdated);
    assert(writeLimitedProcessor.state().writeCount() == 0);
    assert(writeLimitedProcessor.state().objectClass(0) == 0);

    // Empty and unmapped command ranges are rejected without mutating state.
    MaxwellGuestCommandProcessor invalidInputProcessor(buffers);
    const auto empty = invalidInputProcessor.process(guestVa, 0);
    assert(!empty.ok && empty.error == "emptyCommandList");
    const auto unmapped = invalidInputProcessor.process(0xdead0000u, 2);
    assert(!unmapped.ok);
    assert(!unmapped.commandStateUpdated);
    assert(invalidInputProcessor.state().writeCount() == 0);
    assert(invalidInputProcessor.state().objectClass(0) == 0);

    const auto first = processor.process(guestVa, setup.size());
    if (!first.ok || first.recognizedMethods != 7 ||
        !processor.state().vertexStream(0, 0).limitValid) {
        const auto& stream = processor.state().vertexStream(0, 0);
        std::cerr << "setup batch diagnostic: ok=" << first.ok
                  << " packets=" << first.commandPackets
                  << " writes=" << first.methodWrites
                  << " recognized=" << first.recognizedMethods
                  << " unhandled=" << first.unhandledMethods
                  << " limitValid=" << stream.limitValid
                  << " limit=0x" << std::hex << stream.limitAddress << std::dec << "\\n";
        peanuts::maxwell::DecodeResult decoded{};
        std::string decodeError;
        if (peanuts::maxwell::decodeMappedPushbuffer(
                buffers, guestVa, setup.size(), decoded, decodeError)) {
            for (const auto& write : decoded.writes) {
                std::cerr << "decoded method=0x" << std::hex << write.method
                          << " value=0x" << write.value << std::dec << "\\n";
            }
        } else {
            std::cerr << "decode error=" << decodeError << "\\n";
        }
    }
    assert(first.ok && first.commandStateUpdated && first.drawValidationComplete);
    assert(first.recognizedMethods == 7);
    assert(processor.state().vertexStream(0, 0).limitValid);
    assert(first.commandPackets == 7 && first.methodWrites == 7);
    assert(first.drawCommands == 0 && first.draws.empty());
    assert(processor.state().objectClass(0) == kMaxwellBClassId);
    assert(processor.state().vertexStream(0, 0).addressValid);

    const auto second = processor.process(guestVa + 14u * sizeof(uint32_t), draw.size());
    assert(second.ok && second.commandStateUpdated && second.drawValidationComplete);
    if (!(second.drawCommands == 1 && second.readyDraws == 1 && second.rejectedDraws == 0)) {
        const auto& stream = processor.state().vertexStream(0, 0);
        const auto& attr = processor.state().vertexAttribute(0, 0);
        std::cerr << "draw diagnostic: ok=" << second.ok << " error=" << second.error
                  << " commands=" << second.drawCommands << " ready=" << second.readyDraws
                  << " rejected=" << second.rejectedDraws << " candidates=" << second.draws.size()
                  << " stream(enabled/format/address/limit/stride)=" << stream.enabled << "/"
                  << stream.formatValid << "/" << stream.addressValid << "/" << stream.limitValid
                  << "/" << stream.stride << " address=0x" << std::hex << stream.address
                  << " limit=0x" << stream.limitAddress << std::dec
                  << " attr(valid/active/buffer/format/numeric/offset)=" << attr.valid << "/"
                  << attr.active << "/" << static_cast<unsigned>(attr.bufferId) << "/"
                  << static_cast<unsigned>(attr.componentFormat) << "/"
                  << static_cast<unsigned>(attr.numericType) << "/" << attr.offset << "\\n";
        for (const auto& candidate : second.draws) {
            const auto& desc = candidate.description;
            std::cerr << "description: status=" << desc.status
                      << " topology=" << desc.topologySupported
                      << " formats=" << desc.vertexFormatsSupported
                      << " ranges=" << desc.rangesValidated
                      << " instanceRate=" << desc.instanceRateSupported
                      << " attributes=" << desc.attributes.size()
                      << " bindings=" << desc.bindings.size() << "\\n";
        }
    }
    assert(second.drawCommands == 1 && second.readyDraws == 1 && second.rejectedDraws == 0);
    assert(second.draws.size() == 1);
    assert(second.draws[0].description.readyForVulkanPipeline);
    assert(processor.state().drawCount() == 0); // one-shot draw event consumed
    assert(processor.state().objectClass(0) == kMaxwellBClassId);
    assert(processor.state().vertexStream(0, 0).addressValid);

    // Unsupported method writes do not partially commit the batch.
    const size_t writesBeforeUnsupported = processor.state().writeCount();
    const auto rejected = processor.process(
        guestVa + 20u * sizeof(uint32_t), unsupported.size());
    assert(!rejected.ok && rejected.error == "unsupportedMaxwellMethodWrite");
    assert(rejected.unhandledMethods == 1 && rejected.unsupportedMethodWrites == 1);
    assert(!rejected.commandStateUpdated && !rejected.drawValidationComplete);
    assert(processor.state().writeCount() == writesBeforeUnsupported);
    assert(processor.state().objectClass(0) == kMaxwellBClassId);

    // Truncated packets also leave the previously committed register state intact.
    const auto malformed = processor.process(guestVa + 22u * sizeof(uint32_t), 1);
    assert(!malformed.ok && malformed.error == "truncatedPayload");
    assert(processor.state().writeCount() == writesBeforeUnsupported);
    assert(processor.state().objectClass(0) == kMaxwellBClassId);

    processor.reset();
    assert(processor.state().objectClass(0) == 0);
    assert(processor.state().writeCount() == 0);
    assert(processor.state().drawCount() == 0);

    std::cout << "Maxwell guest command processor tests: PASS (state, batching, limits, rejection, reset)\\n";
}
