#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <limits>
#include <atomic>
#include <thread>
#include <functional>

using namespace peanuts::cpu;


void testCompareWriteAtomicityForAllSupportedWidths() {
    constexpr auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    MappedGuestAddressSpace memory(256);
    assert(memory.map(0x5000, 128, rw));
    const std::array<size_t, 5> widths{{1, 2, 4, 8, 16}};

    for (size_t widthIndex = 0; widthIndex < widths.size(); ++widthIndex) {
        const size_t width = widths[widthIndex];
        const uint64_t address = 0x5000 + widthIndex * 16;
        std::array<uint8_t, 16> expected{}, desiredA{}, desiredB{}, observed{};
        for (size_t i = 0; i < width; ++i) {
            expected[i] = static_cast<uint8_t>(0x10 + i + widthIndex);
            desiredA[i] = static_cast<uint8_t>(0x40 + i + widthIndex);
            desiredB[i] = static_cast<uint8_t>(0x80 + i + widthIndex);
        }
        assert(memory.write(address, expected.data(), width));

        std::atomic<unsigned> winners{0};
        std::atomic<unsigned> mismatches{0};
        auto contender = [&](const std::array<uint8_t, 16>& desired) {
            const auto result = memory.compareWrite(
                address, expected.data(), desired.data(), width);
            if (result == GuestCompareWriteResult::Exchanged)
                winners.fetch_add(1, std::memory_order_relaxed);
            else if (result == GuestCompareWriteResult::Mismatch)
                mismatches.fetch_add(1, std::memory_order_relaxed);
        };
        std::thread writerA(contender, std::cref(desiredA));
        std::thread writerB(contender, std::cref(desiredB));
        writerA.join();
        writerB.join();

        assert(winners.load(std::memory_order_relaxed) == 1);
        assert(mismatches.load(std::memory_order_relaxed) == 1);
        assert(memory.read(address, observed.data(), width));
        bool matchesA = true;
        bool matchesB = true;
        for (size_t i = 0; i < width; ++i) {
            matchesA = matchesA && observed[i] == desiredA[i];
            matchesB = matchesB && observed[i] == desiredB[i];
        }
        assert(matchesA || matchesB);
    }
}

int main() {
    constexpr auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    constexpr auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    MappedGuestAddressSpace memory(32);
    MappedGuestAddressSpace isolated(32);

    testCompareWriteAtomicityForAllSupportedWidths();

    // Atmosphere's ARM64 TLR is 0x200 bytes; the host mapping packs eight
    // regions per 4 KiB page and frees the backing page when the last slot exits.
    {
        MappedGuestAddressSpace tlsMemory(2 * MappedGuestAddressSpace::kThreadLocalPageSize);
        std::array<uint64_t, 9> tlsAddresses{};
        for (auto& address : tlsAddresses)
            assert(tlsMemory.allocateThreadLocalRegion(address));
        assert(tlsMemory.mappedBytes() == 2 * MappedGuestAddressSpace::kThreadLocalPageSize);
        assert(tlsMemory.mappingCount() == 2);
        for (size_t i = 0; i < 8; ++i) {
            assert(tlsAddresses[i] % GuestThreadLocalRegionLayout::Size == 0);
            assert((tlsAddresses[i] & ~(uint64_t{0xFFF})) ==
                   (tlsAddresses[0] & ~(uint64_t{0xFFF})));
        }
        assert((tlsAddresses[8] & ~(uint64_t{0xFFF})) !=
               (tlsAddresses[0] & ~(uint64_t{0xFFF})));

        const uint8_t secret[4] = {0xDE, 0xAD, 0xBE, 0xEF};
        // The second page is at a lower VA, so it is visited first by the
        // allocator's ordered page index. Reuse a slot on that page to verify
        // exact-address reclamation without assuming cross-page selection order.
        assert(tlsMemory.write(tlsAddresses[8] +
            GuestThreadLocalRegionLayout::ThreadHandleOffset,
            secret, sizeof(secret)));
        assert(tlsMemory.releaseThreadLocalRegion(tlsAddresses[8]));
        assert(!tlsMemory.releaseThreadLocalRegion(tlsAddresses[8]));
        uint64_t reusedAddress = 0;
        assert(tlsMemory.allocateThreadLocalRegion(reusedAddress));
        assert(reusedAddress == tlsAddresses[8]);
        std::array<uint8_t, GuestThreadLocalRegionLayout::Size> observed{};
        assert(tlsMemory.read(reusedAddress, observed.data(), observed.size()));
        for (uint8_t value : observed) assert(value == 0);

        assert(!tlsMemory.releaseThreadLocalRegion(reusedAddress + 1));
        assert(!tlsMemory.unmap(tlsAddresses[0] & ~uint64_t{0xFFF}));
        assert(!tlsMemory.protect(tlsAddresses[0] & ~uint64_t{0xFFF}, rw));
        assert(tlsMemory.releaseThreadLocalRegion(reusedAddress));
        for (size_t i = 0; i < tlsAddresses.size(); ++i) {
            if (i == 8) continue; // slot was released and allocated again above
            assert(tlsMemory.releaseThreadLocalRegion(tlsAddresses[i]));
        }
        assert(tlsMemory.mappedBytes() == 0 && tlsMemory.mappingCount() == 0);
    }

    // A TLS VA collision is skipped, and budget exhaustion leaves the output
    // zero without inserting partial page or slot metadata.
    {
        MappedGuestAddressSpace collisionMemory(2 * MappedGuestAddressSpace::kThreadLocalPageSize);
        assert(collisionMemory.map(MappedGuestAddressSpace::kThreadLocalArenaTop,
            MappedGuestAddressSpace::kThreadLocalPageSize, rw));
        uint64_t address = UINT64_MAX;
        assert(collisionMemory.allocateThreadLocalRegion(address));
        assert(address != MappedGuestAddressSpace::kThreadLocalArenaTop);
        assert(collisionMemory.releaseThreadLocalRegion(address));
        assert(collisionMemory.unmap(MappedGuestAddressSpace::kThreadLocalArenaTop));
        assert(collisionMemory.mappedBytes() == 0);

        MappedGuestAddressSpace constrained(MappedGuestAddressSpace::kThreadLocalPageSize);
        std::array<uint64_t, MappedGuestAddressSpace::kThreadLocalRegionsPerPage> slots{};
        for (auto& slot : slots) assert(constrained.allocateThreadLocalRegion(slot));
        uint64_t exhaustedAddress = UINT64_MAX;
        assert(!constrained.allocateThreadLocalRegion(exhaustedAddress));
        assert(exhaustedAddress == 0);
        for (auto slot : slots) assert(constrained.releaseThreadLocalRegion(slot));
        assert(constrained.mappedBytes() == 0 && constrained.mappingCount() == 0);
    }

    const std::array<uint8_t, 8> initial{{0x1f, 0x20, 0x03, 0xd5, 4, 3, 2, 1}};
    assert(memory.map(0x1000, initial.size(), rx, initial.data()));
    assert(!memory.map(0x1004, 4, rw)); // overlap
    assert(!memory.map(0x0fff, 2, rw)); // overlap from preceding range
    assert(!memory.map(0x2000, 33, rw)); // budget
    assert(!memory.map(std::numeric_limits<uint64_t>::max() - 1, 4, rw));
    assert(memory.mappedBytes() == 8 && memory.mappingCount() == 1);

    // Compare-and-write is one address-space transaction, not a read followed
    // by a separately locked write. Only one competing writer may consume the
    // same expected value.
    assert(memory.map(0x3000, 16, rw));
    const uint64_t expected = 0x1122334455667788ull;
    const uint64_t desiredA = 0xAAAAAAAAAAAAAAAAull;
    const uint64_t desiredB = 0xBBBBBBBBBBBBBBBBull;
    assert(memory.write(0x3000, reinterpret_cast<const uint8_t*>(&expected),
                        sizeof(expected)));
    std::atomic<unsigned> winners{0};
    auto contender = [&](uint64_t desired) {
        const auto result = memory.compareWrite(
            0x3000, reinterpret_cast<const uint8_t*>(&expected),
            reinterpret_cast<const uint8_t*>(&desired), sizeof(desired));
        if (result == GuestCompareWriteResult::Exchanged) ++winners;
        else assert(result == GuestCompareWriteResult::Mismatch);
    };
    std::thread writerA(contender, desiredA);
    std::thread writerB(contender, desiredB);
    writerA.join();
    writerB.join();
    assert(winners.load() == 1);
    uint64_t winnerValue = 0;
    assert(memory.read(0x3000, reinterpret_cast<uint8_t*>(&winnerValue),
                       sizeof(winnerValue)));
    assert(winnerValue == desiredA || winnerValue == desiredB);

    const uint64_t wrongExpected = expected;
    assert(memory.compareWrite(0x3000,
        reinterpret_cast<const uint8_t*>(&wrongExpected),
        reinterpret_cast<const uint8_t*>(&expected), sizeof(expected)) ==
        GuestCompareWriteResult::Mismatch);
    assert(memory.compareWrite(0x300C,
        reinterpret_cast<const uint8_t*>(&expected),
        reinterpret_cast<const uint8_t*>(&desiredA), sizeof(expected)) ==
        GuestCompareWriteResult::InvalidRange);

    // An exclusive store checks guest write permission only. Its comparison
    // uses the backend's reservation value, not a guest-visible read access.
    const uint64_t writeOnlyInitial = 0x0102030405060708ull;
    const uint64_t writeOnlyDesired = 0x8877665544332211ull;
    assert(isolated.map(0x4000, sizeof(writeOnlyInitial),
                      GuestMemoryPermission::Write,
                      reinterpret_cast<const uint8_t*>(&writeOnlyInitial)));
    assert(isolated.compareWrite(0x4000,
        reinterpret_cast<const uint8_t*>(&writeOnlyInitial),
        reinterpret_cast<const uint8_t*>(&writeOnlyDesired),
        sizeof(writeOnlyDesired)) == GuestCompareWriteResult::Exchanged);
    assert(isolated.protect(0x4000, rw));
    uint64_t writeOnlyReadback = 0;
    assert(isolated.read(0x4000, reinterpret_cast<uint8_t*>(&writeOnlyReadback),
                       sizeof(writeOnlyReadback)));
    assert(writeOnlyReadback == writeOnlyDesired);

    uint32_t instruction = 0;
    assert(memory.fetchCode(0x1000, instruction));
    assert(instruction == 0xd503201f);
    assert(!memory.write(0x1000, initial.data(), 1)); // RX is not writable
    uint8_t byte = 0;
    assert(memory.read(0x1000, &byte, 1) && byte == 0x1f);
    assert(!memory.read(0x1008, &byte, 1)); // unmapped
    assert(!memory.fetchCode(0x1008, instruction));

    assert(memory.protect(0x1000, rw));
    const uint8_t replacement = 0xaa;
    assert(memory.write(0x1000, &replacement, 1));
    assert(!memory.fetchCode(0x1000, instruction)); // no execute permission
    assert(memory.protect(0x1000, rx));
    assert(memory.fetchCode(0x1000, instruction));
    assert((instruction & 0xffu) == 0xaau);

    // Adjacent mappings may satisfy a single access; gaps and permissions may not.
    assert(memory.map(0x1008, 4, rw));
    std::array<uint8_t, 4> across{{9, 8, 7, 6}};
    assert(memory.write(0x1006, across.data(), across.size()) == false);
    assert(memory.protect(0x1000, rw));
    assert(memory.write(0x1006, across.data(), across.size()));
    std::array<uint8_t, 4> readback{};
    assert(memory.read(0x1006, readback.data(), readback.size()));
    assert(readback == across);

    assert(!isolated.read(0x1000, &byte, 1)); // process isolation by instance
    assert(memory.unmap(0x1008));
    assert(!memory.read(0x1006, readback.data(), readback.size())); // no partial read
    assert(memory.mappedBytes() == 24 && memory.mappingCount() == 2);
    memory.clear();
    assert(memory.mappedBytes() == 0 && memory.mappingCount() == 0);
    assert(!memory.unmap(0x1000));
    return 0;
}
