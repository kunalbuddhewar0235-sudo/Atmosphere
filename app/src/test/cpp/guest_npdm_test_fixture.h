#pragma once

#include <array>
#include <cassert>
#include <cstddef>
#include <cstdint>
#include <string_view>
#include <vector>

namespace peanuts::test {

inline std::array<uint8_t, 256> decodeHex256(std::string_view hex) {
    assert(hex.size() == 512);
    auto nibble = [](char c) -> uint8_t {
        if (c >= '0' && c <= '9') return static_cast<uint8_t>(c - '0');
        if (c >= 'a' && c <= 'f') return static_cast<uint8_t>(c - 'a' + 10);
        if (c >= 'A' && c <= 'F') return static_cast<uint8_t>(c - 'A' + 10);
        assert(false);
        return 0;
    };
    std::array<uint8_t, 256> bytes{};
    for (size_t i = 0; i < bytes.size(); ++i)
        bytes[i] = static_cast<uint8_t>((nibble(hex[i * 2]) << 4u) |
                                        nibble(hex[i * 2 + 1]));
    return bytes;
}

inline constexpr std::string_view kNpdmTestTrustModulus =
"c83e3dd52983dcf76cd20ecdadb60541d1ad10086a5ed3bc2d479eb4831e3f86c7994fa23343bc52241751b3fc28f6f81e7d665b1c1350d8d79568dc1ea23bb7e3d9efb6e028dfa02c732c03c52dfbc9227cb866425d08b1644ec204219f76de08474ac2672601ccf9ea51676afcef42fdc5600e69258262864202d81a2efd0cf3d72220a09eb4abbacd83741f6a9d1bfacc6d3c70a54cb1ff9366ce71312f1e1e22911157d4d571d55b04fb6bb6e88445015e1f69223c912f5aacaf0ca5ba476de8e9368e5071d06c7bc6077a9b178c7752d4000bc06fe6d022c4817f507c9c87c168c62773d8a8861fc63337b6f60ad46ef3dfc116cd423950fad3b6ab6ee3";

inline constexpr std::string_view kNpdmTestSignature =
"98cc8ffbdd84540ba315c363e768d4fbd64659074a4310cf9948941890a6bd8ea3f0e66ca3f3bef5afc821e7a96eff8da261dacb072f00d816eb48445f027ffa5f19484c3b7915d7f39edcc5ee57375bfda694e9b13a2e2cf10394d58c6fcc8895560684b4f3fe2e231430a553da98d6a2a1b105f2332a165c0837cc92391f0856e0d0bb6e0b4601f9692b3ef3a26567911243a35db48fce7ffd492bc67749e775d902be12ade2c40839da47ad16588dab24c3a97856014afe7257d83426853c326d0f795a20f3e6bee1692edda1f6cb8b02e2286b2271049a9fec5c2face7ed4099e2218196f75ff09ca4ffe38fe4db05fca379e7416bc942b23226195aade0";

inline void put32(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    assert(offset <= bytes.size() && bytes.size() - offset >= 4);
    for (size_t i = 0; i < 4; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (8u * i));
}

inline void put64(std::vector<uint8_t>& bytes, size_t offset, uint64_t value) {
    assert(offset <= bytes.size() && bytes.size() - offset >= 8);
    for (size_t i = 0; i < 8; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (8u * i));
}

inline uint32_t kernelFlags(uint32_t minPriority, uint32_t maxPriority,
                            uint32_t minCore, uint32_t maxCore) {
    return 0x7u | (maxPriority << 4u) | (minPriority << 10u) |
           (minCore << 16u) | (maxCore << 24u);
}

inline std::vector<uint8_t> makeSignedNpdm() {
    constexpr uint32_t acidOffset = 0x80;
    constexpr uint32_t acidSize = 0x244;
    constexpr uint32_t aciOffset = acidOffset + acidSize;
    constexpr uint32_t aciSize = 0x44;
    std::vector<uint8_t> npdm(aciOffset + aciSize, 0);

    put32(npdm, 0x00, 0x4154454Du); // META
    put32(npdm, 0x04, 0);          // ACID signature key generation
    npdm[0x0E] = 20;                // main_thread_priority
    npdm[0x0F] = 2;                 // default_cpu_id
    put32(npdm, 0x70, aciOffset);
    put32(npdm, 0x74, aciSize);
    put32(npdm, 0x78, acidOffset);
    put32(npdm, 0x7C, acidSize);

    for (size_t i = 0; i < 256; ++i)
        npdm[acidOffset + 0x100 + i] = static_cast<uint8_t>((i * 7u + 3u) & 0xffu);
    put32(npdm, acidOffset + 0x200, 0x44494341u); // ACID
    put32(npdm, acidOffset + 0x204, 0x144);       // signed bytes from modulus
    npdm[acidOffset + 0x208] = 1;
    put32(npdm, acidOffset + 0x20C, 1);           // production metadata
    put64(npdm, acidOffset + 0x210, 0x0100000000001000ull);
    put64(npdm, acidOffset + 0x218, 0x0100000000002000ull);
    put32(npdm, acidOffset + 0x230, 0x240);
    put32(npdm, acidOffset + 0x234, 4);
    put32(npdm, acidOffset + 0x240, kernelFlags(4, 63, 0, 3));

    put32(npdm, aciOffset, 0x30494341u); // ACI0
    put64(npdm, aciOffset + 0x10, 0x0100000000001234ull);
    put32(npdm, aciOffset + 0x30, 0x40);
    put32(npdm, aciOffset + 0x34, 4);
    put32(npdm, aciOffset + 0x40, kernelFlags(10, 30, 1, 2));

    const auto signature = decodeHex256(kNpdmTestSignature);
    for (size_t i = 0; i < signature.size(); ++i)
        npdm[acidOffset + i] = signature[i];
    return npdm;
}

inline std::array<uint8_t, 256> testTrustModulus() {
    return decodeHex256(kNpdmTestTrustModulus);
}

} // namespace peanuts::test
