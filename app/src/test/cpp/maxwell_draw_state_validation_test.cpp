#include "maxwell_draw_state_validation.h"
#include "guest_gpu_memory.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>

using namespace peanuts::maxwell;
using peanuts::gpu::TegraGpuAddressSpace;
using peanuts::gpu::TegraGpuBufferValidation;

static void method(std::vector<uint32_t>& words, uint16_t m, uint32_t v) {
    words.push_back((5u << 29u) | (1u << 16u) | (m >> 2u));
    words.push_back(v);
}

int main() {
    TegraGpuAddressSpace as;
    assert(as.addVaRegion(0x10000000, 0x1000, 16));
    assert(as.registerMetadataMemory(21, 0x10000));
    uint64_t va = 0;
    assert(as.allocateSpace(16, 0x1000, 0x1000, va));
    assert(as.mapBufferAt(21, 0, 0x800, va));
    TegraGpuBufferValidation buffers(as);

    std::vector<uint32_t> words;
    method(words, 0x0000, kMaxwellBClassId);
    // A0 active, R32G32B32, FLOAT.
    method(words, 0x1160, (2u << 21u) | (7u << 27u));
    method(words, 0x1c00, 0x1010u);
    method(words, 0x1c04, 0x0u);
    method(words, 0x1c08, static_cast<uint32_t>(va));
    method(words, 0x1f00, static_cast<uint32_t>(va >> 32u));
    method(words, 0x1f04, static_cast<uint32_t>(va + 0x7ff));
    method(words, 0x1880, 0u);
    method(words, 0x1c0c, 1u);
    method(words, 0x0d74, 0u); // DrawArraysFirst
    method(words, 0x1618, 4u); // VertexBeginGl: triangle list
    method(words, 0x0d78, 3u); // DrawArraysCount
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
    assert(report[0].vertexFetchRangesValidated);
    assert(report[0].allReferencedAddressesMapped);
    assert(report[0].status == "vertexFetchRangesValidated");

    // A draw whose final vertex fetch crosses the mapped allocation is rejected.
    std::vector<uint32_t> edgeWords;
    method(edgeWords, 0x0000, kMaxwellBClassId);
    method(edgeWords, 0x1160, (2u << 21u) | (7u << 27u));
    method(edgeWords, 0x1c00, 0x1010u);
    method(edgeWords, 0x1c04, 0u);
    method(edgeWords, 0x1c08, static_cast<uint32_t>(va + 0x7f0));
    method(edgeWords, 0x1f00, static_cast<uint32_t>(va >> 32u));
    method(edgeWords, 0x1f04, static_cast<uint32_t>(va + 0xfff));
    method(edgeWords, 0x1880, 0u);
    method(edgeWords, 0x0d74, 0u);
    method(edgeWords, 0x1618, 4u);
    method(edgeWords, 0x0d78, 3u);
    const auto edgeDecoded = decodePushbuffer(edgeWords.data(), edgeWords.size());
    MaxwellBState edgeState;
    assert(edgeDecoded.ok && edgeState.apply(edgeDecoded).ok);
    MaxwellDrawStateValidator edgeValidator(edgeState, buffers);
    std::vector<DrawStateDiagnostic> edgeReport;
    assert(edgeValidator.build(0, edgeReport));
    assert(!edgeReport[0].vertexFetchRangesValidated);
    assert(!edgeReport[0].allReferencedAddressesMapped);
    assert(edgeReport[0].status == "vertexFetchRangeNotMapped");

    // The guest VertexArrayLimit is enforced even when the GPU mapping itself is larger.
    std::vector<uint32_t> limitWords;
    method(limitWords, 0x0000, kMaxwellBClassId);
    method(limitWords, 0x1160, (2u << 21u) | (7u << 27u));
    method(limitWords, 0x1c00, 0x1010u);
    method(limitWords, 0x1c04, static_cast<uint32_t>(va >> 32u));
    method(limitWords, 0x1c08, static_cast<uint32_t>(va));
    method(limitWords, 0x1f00, static_cast<uint32_t>(va >> 32u));
    method(limitWords, 0x1f04, static_cast<uint32_t>(va + 31u));
    method(limitWords, 0x1880, 0u);
    method(limitWords, 0x0d74, 0u);
    method(limitWords, 0x1618, 4u);
    method(limitWords, 0x0d78, 3u);
    const auto limitDecoded = decodePushbuffer(limitWords.data(), limitWords.size());
    MaxwellBState limitState;
    assert(limitDecoded.ok && limitState.apply(limitDecoded).ok);
    MaxwellDrawStateValidator limitValidator(limitState, buffers);
    std::vector<DrawStateDiagnostic> limitReport;
    assert(limitValidator.build(0, limitReport));
    assert(!limitReport[0].vertexFetchRangesValidated);
    assert(limitReport[0].status == "vertexFetchRangeNotMapped");

    // Indexed draws validate the index-buffer mapping but never claim vertex
    // fetch safety until the referenced index values are available.
    std::vector<uint32_t> indexedWords;
    method(indexedWords, 0x0000, kMaxwellBClassId);
    method(indexedWords, 0x1160, (2u << 21u) | (7u << 27u));
    method(indexedWords, 0x1c00, 0x1010u);
    method(indexedWords, 0x1c04, 0u);
    method(indexedWords, 0x1c08, static_cast<uint32_t>(va));
    method(indexedWords, 0x1f00, static_cast<uint32_t>(va >> 32u));
    method(indexedWords, 0x1f04, static_cast<uint32_t>(va + 0x7ff));
    method(indexedWords, 0x1880, 0u);
    method(indexedWords, 0x17c8, 0u);
    method(indexedWords, 0x17cc, static_cast<uint32_t>(va + 0x100));
    method(indexedWords, 0x17d0, 0u);
    method(indexedWords, 0x17d4, static_cast<uint32_t>(va + 0x1ff));
    method(indexedWords, 0x17d8, 0u);
    method(indexedWords, 0x17dc, 0u); // DrawElementsFirst
    method(indexedWords, 0x1618, 4u); // VertexBeginGl
    method(indexedWords, 0x17e0, 3u); // DrawElementsCount
    const auto indexedDecoded = decodePushbuffer(indexedWords.data(), indexedWords.size());
    MaxwellBState indexedState;
    assert(indexedDecoded.ok && indexedState.apply(indexedDecoded).ok);
    MaxwellDrawStateValidator indexedValidator(indexedState, buffers);
    std::vector<DrawStateDiagnostic> indexedReport;
    assert(indexedValidator.build(0, indexedReport));
    assert(indexedReport[0].indexBufferMapped);
    assert(indexedReport[0].indexBufferBytes == 0xff);
    assert(!indexedReport[0].vertexFetchRangesValidated);
    assert(!indexedReport[0].allReferencedAddressesMapped);
    assert(indexedReport[0].status == "indexedVertexValuesUnavailable");

    // Once the backing allocation is attached, index values are decoded and
    // the full min..max referenced vertex span is checked for each attribute.
    peanuts::gpu::GuestGpuMemory guestMemory;
    std::vector<uint8_t> backing(0x10000, 0);
    backing[0x100] = 2;
    backing[0x101] = 5;
    backing[0x102] = 1;
    const auto guestAllocation = guestMemory.mapAllocation(21, backing.data(), backing.size());
    assert(guestAllocation.ok && guestAllocation.generation != 0);
    assert(as.unmapBuffer(va));
    assert(as.unregisterMemory(21));
    assert(as.registerMemory(21, backing.size(), guestAllocation.generation));
    assert(as.mapBufferAt(21, 0, 0x800, va));
    TegraGpuBufferValidation readableBuffers(as, &guestMemory);
    MaxwellDrawStateValidator readableIndexedValidator(indexedState, readableBuffers);
    std::vector<DrawStateDiagnostic> readableIndexedReport;
    assert(readableIndexedValidator.build(0, readableIndexedReport));
    assert(readableIndexedReport[0].indexBufferMapped);
    assert(readableIndexedReport[0].indexValuesReadable);
    std::cerr << "indexed min/max: " << readableIndexedReport[0].minimumReferencedVertex << "/" << readableIndexedReport[0].maximumReferencedVertex << "\\n";
    assert(readableIndexedReport[0].minimumReferencedVertex == 1);
    assert(readableIndexedReport[0].maximumReferencedVertex == 5);
    assert(readableIndexedReport[0].vertexFetchRangesValidated);
    assert(readableIndexedReport[0].allReferencedAddressesMapped);
    assert(readableIndexedReport[0].status == "vertexFetchRangesValidated");

    // An index that points beyond the mapped vertex stream is rejected.
    const uint8_t outOfRangeIndex = 255;
    assert(guestMemory.writeAllocation(21, 0x101, &outOfRangeIndex, 1).ok);
    TegraGpuBufferValidation outOfRangeBuffers(as, &guestMemory);
    MaxwellDrawStateValidator outOfRangeValidator(indexedState, outOfRangeBuffers);
    std::vector<DrawStateDiagnostic> outOfRangeReport;
    assert(outOfRangeValidator.build(0, outOfRangeReport));
    assert(outOfRangeReport[0].indexValuesReadable);
    assert(!outOfRangeReport[0].vertexFetchRangesValidated);
    assert(!outOfRangeReport[0].allReferencedAddressesMapped);
    assert(outOfRangeReport[0].status == "vertexFetchRangeNotMapped");


    // A guest draw count must not drive an unbounded host allocation. The
    // diagnostic cap is checked before trying to resolve/read the index span.
    std::vector<uint32_t> oversizedIndexWords;
    method(oversizedIndexWords, 0x0000, kMaxwellBClassId);
    method(oversizedIndexWords, 0x1160, (2u << 21u) | (7u << 27u));
    method(oversizedIndexWords, 0x1c00, 0x1010u);
    method(oversizedIndexWords, 0x1c04, 0u);
    method(oversizedIndexWords, 0x1c08, static_cast<uint32_t>(va));
    method(oversizedIndexWords, 0x1f00, static_cast<uint32_t>(va >> 32u));
    method(oversizedIndexWords, 0x1f04, static_cast<uint32_t>(va + 0x7ff));
    method(oversizedIndexWords, 0x1880, 0u);
    method(oversizedIndexWords, 0x17c8, 0u);
    method(oversizedIndexWords, 0x17cc, static_cast<uint32_t>(va + 0x100));
    method(oversizedIndexWords, 0x17d0, 0u);
    method(oversizedIndexWords, 0x17d4, static_cast<uint32_t>(va + 0x1000000));
    method(oversizedIndexWords, 0x17d8, 2u); // UInt32
    method(oversizedIndexWords, 0x17dc, 0u);
    method(oversizedIndexWords, 0x1618, 4u);
    method(oversizedIndexWords, 0x17e0,
           static_cast<uint32_t>(MaxwellDrawStateValidator::kMaximumIndexReadBytes / 4u + 1u));
    const auto oversizedDecoded = decodePushbuffer(
        oversizedIndexWords.data(), oversizedIndexWords.size());
    MaxwellBState oversizedState;
    assert(oversizedDecoded.ok && oversizedState.apply(oversizedDecoded).ok);
    MaxwellDrawStateValidator oversizedValidator(oversizedState, buffers);
    std::vector<DrawStateDiagnostic> oversizedReport;
    assert(oversizedValidator.build(0, oversizedReport));
    assert(oversizedReport.size() == 1);
    assert(oversizedReport[0].indexReadLimitExceeded);
    assert(!oversizedReport[0].indexValuesReadable);
    assert(!oversizedReport[0].allReferencedAddressesMapped);
    assert(oversizedReport[0].status == "indexReadLimitExceeded");

    std::vector<DrawStateDiagnostic> untouched;
    assert(!validator.build(1, untouched));
    assert(validator.error() == "noDrawsForSubchannel");

    MaxwellBState incomplete;
    std::vector<uint32_t> noBindings;
    method(noBindings, 0x0000, kMaxwellBClassId);
    method(noBindings, 0x0d74, 0u);
    method(noBindings, 0x1618, 4u);
    method(noBindings, 0x0d78, 3u);
    const auto d2 = decodePushbuffer(noBindings.data(), noBindings.size());
    assert(d2.ok && incomplete.apply(d2).ok);
    MaxwellDrawStateValidator bad(incomplete, buffers);
    std::vector<DrawStateDiagnostic> badReport;
    assert(bad.build(0, badReport));
    assert(!badReport[0].vertexBindingsComplete);
    assert(!badReport[0].allReferencedAddressesMapped);

    std::cout << "Maxwell draw-state diagnostic tests: PASS\n";
}
