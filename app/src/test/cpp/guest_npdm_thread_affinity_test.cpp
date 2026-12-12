#include "guest_npdm_thread_affinity.h"

#include <cassert>
#include <cstdint>
#include <string>
#include <vector>

namespace {

void put32(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    assert(offset + sizeof(value) <= bytes.size());
    for (size_t i = 0; i < sizeof(value); ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}

uint32_t corePriority(uint32_t minPriority, uint32_t maxPriority,
                      uint32_t minCore, uint32_t maxCore) {
    return 0x7u | (maxPriority << 4u) | (minPriority << 10u) |
           (minCore << 16u) | (maxCore << 24u);
}

std::vector<uint8_t> validNpdm() {
    constexpr uint32_t acidOffset = 0x80;
    constexpr uint32_t acidSize = 0x244;
    constexpr uint32_t aciOffset = acidOffset + acidSize;
    constexpr uint32_t aciSize = 0x44;
    std::vector<uint8_t> bytes(aciOffset + aciSize, 0);

    put32(bytes, 0x00, 0x4154454Du); // META
    bytes[0x0E] = 20;                // main_thread_priority
    bytes[0x0F] = 2;                 // default_cpu_id
    put32(bytes, 0x70, aciOffset);
    put32(bytes, 0x74, aciSize);
    put32(bytes, 0x78, acidOffset);
    put32(bytes, 0x7C, acidSize);

    put32(bytes, acidOffset + 0x200, 0x44494341u); // ACID
    put32(bytes, acidOffset + 0x230, 0x240);       // KAC offset
    put32(bytes, acidOffset + 0x234, 4);           // KAC size
    put32(bytes, acidOffset + 0x240, corePriority(4, 63, 0, 3));

    put32(bytes, aciOffset + 0x00, 0x30494341u); // ACI0
    put32(bytes, aciOffset + 0x30, 0x40);        // KAC offset
    put32(bytes, aciOffset + 0x34, 4);           // KAC size
    put32(bytes, aciOffset + 0x40, corePriority(10, 30, 1, 2));
    return bytes;
}

void expectRejected(const std::vector<uint8_t>& bytes) {
    peanuts::runtime::GuestNpdmThreadAffinity profile{};
    profile.coreMask = 0xFFFFFFFFu;
    profile.idealCoreId = 123;
    std::string error = "stale error";
    const bool parsed = peanuts::runtime::parseGuestNpdmThreadAffinity(
        bytes.empty() ? nullptr : bytes.data(), bytes.size(), profile, &error);
    assert(!parsed);
    assert(!error.empty());
    assert(profile.coreMask == 0);
    assert(profile.idealCoreId == -1);
    assert(profile.minimumThreadPriority == -1);
    assert(profile.maximumThreadPriority == -1);
    assert(profile.mainThreadPriority == -1);
}

} // namespace

int main() {
    using peanuts::runtime::GuestNpdmThreadAffinity;
    using peanuts::runtime::parseGuestNpdmThreadAffinity;

    auto bytes = validNpdm();
    GuestNpdmThreadAffinity profile{};
    std::string error = "stale error";
    assert(parseGuestNpdmThreadAffinity(bytes.data(), bytes.size(), profile, &error));
    assert(error.empty());
    assert(profile.coreMask == 0b0110u);
    assert(profile.idealCoreId == 2);
    assert(profile.minimumThreadPriority == 10);
    assert(profile.maximumThreadPriority == 30);
    assert(profile.mainThreadPriority == 20);

    expectRejected({});
    expectRejected(std::vector<uint8_t>(0x7F, 0));
    auto bad = bytes;
    bad[0] = 0;
    expectRejected(bad);
    expectRejected(std::vector<uint8_t>(0x8001, 0));

    bad = bytes;
    put32(bad, 0x70, 0xFFFFFFF0u);
    expectRejected(bad);
    bad = bytes;
    put32(bad, 0x70, 0x90u); // ACI0/ACID overlap.
    expectRejected(bad);
    bad = bytes;
    put32(bad, 0x80 + 0x200, 0);
    expectRejected(bad);
    bad = bytes;
    put32(bad, (0x80 + 0x244), 0);
    expectRejected(bad);

    // KAC ranges must be internally bounded and word aligned.
    bad = bytes;
    put32(bad, 0x80 + 0x230, 0xFFFFFFFFu);
    expectRejected(bad);
    bad = bytes;
    put32(bad, 0x80 + 0x234, 5);
    expectRejected(bad);
    bad = bytes;
    put32(bad, 0x80 + 0x244 + 0x34, 5);
    expectRejected(bad);

    // Missing or duplicated KernelFlags capabilities are ambiguous/invalid.
    bad = bytes;
    put32(bad, 0x80 + 0x244 + 0x40, 0x6u);
    expectRejected(bad);
    bad = bytes;
    bad.resize(bad.size() + 4, 0);
    put32(bad, 0x74, 0x48);
    put32(bad, 0x80 + 0x244 + 0x34, 8);
    put32(bad, 0x80 + 0x244 + 0x44, corePriority(10, 30, 1, 2));
    expectRejected(bad);

    // The process capability must be a valid user-priority/core range.
    bad = bytes;
    put32(bad, 0x80 + 0x244 + 0x40, corePriority(10, 30, 1, 4));
    expectRejected(bad);
    bad = bytes;
    put32(bad, 0x80 + 0x244 + 0x40, corePriority(10, 30, 3, 2));
    expectRejected(bad);
    bad = bytes;
    put32(bad, 0x80 + 0x244 + 0x40, corePriority(3, 30, 1, 2));
    expectRejected(bad);
    bad = bytes;
    put32(bad, 0x80 + 0x244 + 0x40, corePriority(30, 10, 1, 2));
    expectRejected(bad);

    // ACI0 must not exceed the ACID KernelFlags authorization.
    bad = bytes;
    put32(bad, 0x80 + 0x240, corePriority(4, 63, 1, 3));
    put32(bad, 0x80 + 0x244 + 0x40, corePriority(10, 30, 0, 2));
    expectRejected(bad);
    bad = bytes;
    put32(bad, 0x80 + 0x240, corePriority(4, 35, 0, 3));
    put32(bad, 0x80 + 0x244 + 0x40, corePriority(10, 40, 1, 2));
    expectRejected(bad);

    // NPDM's selected startup CPU and priority must be inside the extracted
    // process policy; otherwise StartProcess would reject this profile.
    bad = bytes;
    bad[0x0F] = 0;
    expectRejected(bad);
    bad = bytes;
    bad[0x0E] = 31;
    expectRejected(bad);

    return 0;
}
