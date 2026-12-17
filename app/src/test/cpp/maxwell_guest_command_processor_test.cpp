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
    return (5u << 29u) | (1u << 16u) | (static_cast<uint32_t>(subchannel) << 13u) |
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
    uint64_t guestVa = 0;
    assert(addressSpace.allocateSpace(4, 0x1000, 0x1000, guestVa));
    std::vector<uint8_t> backing(0x4000, 0);

    // Batch 1 establishes object, vertex format and a mapped vertex stream.
    std::vector<uint32_t> setup;
    appendMethod(setup, 0, 0x0000, kMaxwellBClassId);
    appendMethod(setup, 0, 0x1160, (2u << 21u) | (7u << 27u));
    appendMethod(setup, 0, 0x1c00, 0x1010u); // enabled, 16-byte stride
    appendMethod(setup, 0, 0x1c04, 0u);      // address high
    appendMethod(setup, 0, 0x1c08, static_cast<uint32_t>(guestVa));
    appendMethod(setup, 0, 0x1f00, static_cast<uint32_t>((guestVa + 0xfffu) >> 32u)); // VertexArrayLimit high
    appendMethod(setup, 0, 0x1f04, static_cast<uint32_t>(guestVa + 0xfffu)); // VertexArrayLimit low
    appendMethod(setup, 0, 0x1880, 0u); // explicitly per-vertex (not per-instance)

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

    // Encode command data only after allocateSpace has supplied the real GPU VA.
    // Otherwise the stream address/limit methods above would capture zero.
    for (size_t i = 0; i < setup.size(); ++i) storeWord(backing, i, setup[i]);
    for (size_t i = 0; i < draw.size(); ++i) storeWord(backing, 16u + i, draw[i]);
    for (size_t i = 0; i < unsupported.size(); ++i) storeWord(backing, 22u + i, unsupported[i]);
    storeWord(backing, 24u, truncatedHeader);

    // GuestGpuMemory copies its source bytes at map time, so create the
    // backing allocation only after all command words have been written.
    peanuts::gpu::GuestGpuMemory memory;
    const auto allocation = memory.mapAllocation(7, backing.data(), backing.size());
    assert(allocation.ok && allocation.generation != 0);
    assert(addressSpace.registerMemory(7, backing.size(), allocation.generation));
    assert(addressSpace.mapBufferAt(7, 0, backing.size(), guestVa));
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
    assert(first.ok && first.commandStateUpdated && first.drawValidationComplete);
    assert(first.recognizedMethods == 8);
    assert(processor.state().vertexStream(0, 0).limitValid);
    assert(first.commandPackets == 8 && first.methodWrites == 8);
    assert(first.drawCommands == 0 && first.draws.empty());
    assert(processor.state().objectClass(0) == kMaxwellBClassId);
    assert(processor.state().vertexStream(0, 0).addressValid);

    const auto second = processor.process(guestVa + 16u * sizeof(uint32_t), draw.size());
    assert(second.ok && second.commandStateUpdated && second.drawValidationComplete);
    assert(second.drawCommands == 1 && second.readyDraws == 1 && second.rejectedDraws == 0);
    assert(second.draws.size() == 1);
    assert(second.draws[0].description.readyForVulkanPipeline);
    assert(processor.state().drawCount() == 0); // one-shot draw event consumed
    assert(processor.state().objectClass(0) == kMaxwellBClassId);
    assert(processor.state().vertexStream(0, 0).addressValid);

    // Unsupported method writes do not partially commit the batch.
    const size_t writesBeforeUnsupported = processor.state().writeCount();
    const auto rejected = processor.process(
        guestVa + 22u * sizeof(uint32_t), unsupported.size());
    assert(!rejected.ok && rejected.error == "unsupportedMaxwellMethodWrite");
    assert(rejected.unhandledMethods == 1 && rejected.unsupportedMethodWrites == 1);
    assert(!rejected.commandStateUpdated && !rejected.drawValidationComplete);
    assert(processor.state().writeCount() == writesBeforeUnsupported);
    assert(processor.state().objectClass(0) == kMaxwellBClassId);

    // Truncated packets also leave the previously committed register state intact.
    const auto malformed = processor.process(guestVa + 24u * sizeof(uint32_t), 1);
    assert(!malformed.ok && malformed.error == "truncatedPayload");
    assert(processor.state().writeCount() == writesBeforeUnsupported);
    assert(processor.state().objectClass(0) == kMaxwellBClassId);

    // Two draws in one batch update the same vertex stream between draw
    // triggers. Each descriptor must retain the address visible at its own
    // trigger, rather than both inheriting the final register value.
    std::vector<uint32_t> multiDrawWords;
    appendMethod(multiDrawWords, 0, 0x0000, kMaxwellBClassId);
    appendMethod(multiDrawWords, 0, 0x1160, (2u << 21u) | (7u << 27u));
    appendMethod(multiDrawWords, 0, 0x1c00, 0x1010u);
    appendMethod(multiDrawWords, 0, 0x1c04, 0u);
    appendMethod(multiDrawWords, 0, 0x1c08, static_cast<uint32_t>(guestVa));
    appendMethod(multiDrawWords, 0, 0x1f00, 0u);
    appendMethod(multiDrawWords, 0, 0x1f04, static_cast<uint32_t>(guestVa + 0xfffu));
    appendMethod(multiDrawWords, 0, 0x1880, 0u);
    // Raw render state is updated before draw 1 and snapshotted at its trigger.
    appendMethod(multiDrawWords, 0, 0x0808, 1920u);
    appendMethod(multiDrawWords, 0, 0x0a00, 0x3f800000u);
    appendMethod(multiDrawWords, 0, 0x0c00, 0x07800010u);
    appendMethod(multiDrawWords, 0, 0x0e00, 1u);
    appendMethod(multiDrawWords, 0, 0x0d74, 0u);
    appendMethod(multiDrawWords, 0, 0x1618, 4u);
    appendMethod(multiDrawWords, 0, 0x0d78, 3u); // draw 1 snapshots first render state
    appendMethod(multiDrawWords, 0, 0x1c04, 0u);
    appendMethod(multiDrawWords, 0, 0x1c08, static_cast<uint32_t>(guestVa + 0x100u));
    // Change target, viewport, clip and scissor state before draw 2.
    appendMethod(multiDrawWords, 0, 0x0808, 1280u);
    appendMethod(multiDrawWords, 0, 0x0a00, 0x40000000u);
    appendMethod(multiDrawWords, 0, 0x0c00, 0x04380020u);
    appendMethod(multiDrawWords, 0, 0x0e00, 0u);
    appendMethod(multiDrawWords, 0, 0x0d74, 1u);
    appendMethod(multiDrawWords, 0, 0x0d78, 3u); // draw 2 snapshots updated render state

    std::vector<uint8_t> multiDrawBytes(multiDrawWords.size() * sizeof(uint32_t));
    for (size_t i = 0; i < multiDrawWords.size(); ++i)
        storeWord(multiDrawBytes, i, multiDrawWords[i]);
    assert(memory.writeAllocation(7, 0x2000u, multiDrawBytes.data(),
                                  multiDrawBytes.size()).ok);
    MaxwellGuestCommandProcessor multiDrawProcessor(buffers);
    const auto multiDraw = multiDrawProcessor.process(
        guestVa + 0x2000u, multiDrawWords.size());
    assert(multiDraw.ok && multiDraw.drawCommands == 2);
    assert(multiDraw.draws.size() == 2);
    assert(multiDraw.draws[0].description.bindings.size() == 1);
    assert(multiDraw.draws[1].description.bindings.size() == 1);
    assert(multiDraw.draws[0].description.bindings[0].gpuAddress == guestVa);
    assert(multiDraw.draws[1].description.bindings[0].gpuAddress == guestVa + 0x100u);
    // Render-state snapshots must be per-draw, not the final batch state.
    const auto firstRender = multiDraw.draws[0].description.renderState;
    const auto secondRender = multiDraw.draws[1].description.renderState;
    assert(firstRender && secondRender);
    assert(firstRender->colorTargets[0].width.valid);
    assert(firstRender->colorTargets[0].width.raw == 1920u);
    assert(secondRender->colorTargets[0].width.valid);
    assert(secondRender->colorTargets[0].width.raw == 1280u);
    assert(firstRender->viewportTransforms[0].scaleX.valid && firstRender->viewportTransforms[0].scaleX.raw == 0x3f800000u);
    assert(secondRender->viewportTransforms[0].scaleX.valid && secondRender->viewportTransforms[0].scaleX.raw == 0x40000000u);
    assert(firstRender->viewportClips[0].horizontal.valid && firstRender->viewportClips[0].horizontal.raw == 0x07800010u);
    assert(secondRender->viewportClips[0].horizontal.valid && secondRender->viewportClips[0].horizontal.raw == 0x04380020u);
    assert(firstRender->scissors[0].enable.valid && firstRender->scissors[0].enable.raw == 1u);
    assert(secondRender->scissors[0].enable.valid && secondRender->scissors[0].enable.raw == 0u);

    // B197 render-target, viewport and scissor methods are captured as raw
    // state while unrelated unknown methods continue to reject transactionally.
    std::vector<uint32_t> renderStateWords;
    appendMethod(renderStateWords, 0, 0x0000, kMaxwellBClassId);
    appendMethod(renderStateWords, 0, 0x0808, 1920u); // color target 0 width
    appendMethod(renderStateWords, 0, 0x0a00, 0x3f800000u); // viewport 0 scale X bits
    appendMethod(renderStateWords, 0, 0x0c00, 0x07800010u); // viewport 0 clip
    appendMethod(renderStateWords, 0, 0x0e00, 1u); // scissor 0 enable
    std::vector<uint8_t> renderStateBytes(
        renderStateWords.size() * sizeof(uint32_t));
    for (size_t i = 0; i < renderStateWords.size(); ++i)
        storeWord(renderStateBytes, i, renderStateWords[i]);
    assert(memory.writeAllocation(7, 0x3000u, renderStateBytes.data(),
                                  renderStateBytes.size()).ok);
    const auto renderStateResult = processor.process(
        guestVa + 0x3000u, renderStateWords.size());
    assert(renderStateResult.ok && renderStateResult.commandStateUpdated);
    assert(renderStateResult.drawCommands == 0);
    assert(renderStateResult.renderStateWrites == 4);
    assert(renderStateResult.unhandledMethods == 0);
    assert(renderStateResult.unsupportedMethodWrites == 0);
    assert(processor.renderState().colorTarget(0, 0).width.valid);
    assert(processor.renderState().colorTarget(0, 0).width.raw == 1920u);
    assert(processor.renderState().viewportTransform(0, 0).scaleX.valid);
    assert(processor.renderState().viewportTransform(0, 0).scaleX.raw == 0x3f800000u);
    assert(processor.renderState().viewportClip(0, 0).horizontal.raw == 0x07800010u);
    assert(processor.renderState().scissor(0, 0).enable.raw == 1u);

    processor.reset();
    assert(processor.state().objectClass(0) == 0);
    assert(processor.state().writeCount() == 0);
    assert(processor.state().drawCount() == 0);
    assert(processor.renderState().objectClass(0) == 0);
    assert(processor.renderState().writeCount() == 0);
    assert(!processor.renderState().colorTarget(0, 0).width.valid);

    std::cout << "Maxwell guest command processor tests: PASS (state, batching, limits, rejection, reset)\\n";
}
