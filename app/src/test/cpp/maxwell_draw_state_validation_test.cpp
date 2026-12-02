#include "maxwell_draw_state_validation.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>

using namespace peanuts::maxwell;
using peanuts::gpu::TegraGpuAddressSpace;
using peanuts::gpu::TegraGpuBufferValidation;

static void method(std::vector<uint32_t>& words, uint16_t m, uint32_t v) {
    words.push_back((3u << 29u) | (m >> 2u));
    words.push_back(v);
}

int main() {
    TegraGpuAddressSpace as;
    assert(as.addVaRegion(0x10000000, 0x1000, 16));
    assert(as.registerMemory(21, 0x10000));
    uint64_t va = 0;
    assert(as.allocateSpace(16, 0x1000, 0x1000, va));
    assert(as.mapBufferAt(21, 0, 0x10000, va));
    TegraGpuBufferValidation buffers(as);

    std::vector<uint32_t> words;
    method(words, 0x0000, kMaxwellBClassId);
    // Attribute 0 references stream 0. Preserve format fields as opaque bits.
    method(words, 0x1160, 0x00000000u);
    // Stream 0: stride 16, enabled; address high/low; frequency.
    method(words, 0x1c00, 0x1000u);
    method(words, 0x1c04, 0x0u);
    method(words, 0x1c08, static_cast<uint32_t>(va));
    method(words, 0x1c0c, 1u);
    // Non-indexed draw: topology 4, count 3, first 0.
    method(words, 0x1214, (4u << 28u) | (3u << 16u));
    const auto decoded = decodePushbuffer(words.data(), words.size());
    assert(decoded.ok);
    MaxwellBState state;
    const auto applied = state.apply(decoded);
    assert(applied.ok && applied.draws == 1);

    MaxwellDrawStateValidator validator(state, buffers);
    std::vector<DrawStateDiagnostic> report;
    assert(validator.build(0, report));
    assert(report.size() == 1);
    assert(report[0].vertexBindingsComplete);
    assert(report[0].allReferencedAddressesMapped);
    assert(report[0].status == "diagnosticStateValidated");

    std::vector<DrawStateDiagnostic> untouched;
    assert(!validator.build(1, untouched));
    assert(validator.error() == "noDrawsForSubchannel");

    // Explicitly verify that no output is generated for a draw lacking bindings.
    MaxwellBState incomplete;
    std::vector<uint32_t> noBindings;
    method(noBindings, 0x0000, kMaxwellBClassId);
    method(noBindings, 0x1214, (4u << 28u) | (3u << 16u));
    const auto d2 = decodePushbuffer(noBindings.data(), noBindings.size());
    assert(d2.ok && incomplete.apply(d2).ok);
    MaxwellDrawStateValidator bad(incomplete, buffers);
    std::vector<DrawStateDiagnostic> badReport;
    assert(bad.build(0, badReport));
    assert(!badReport[0].vertexBindingsComplete);
    assert(!badReport[0].allReferencedAddressesMapped);

    std::cout << "Maxwell draw-state diagnostic tests: PASS\n";
}
