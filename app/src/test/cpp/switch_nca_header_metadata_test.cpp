#include "switch_nca_header_metadata.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <vector>

using namespace peanuts::content;

namespace {
void put32(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    for (size_t i = 0; i < 4; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}
void put64(std::vector<uint8_t>& bytes, size_t offset, uint64_t value) {
    put32(bytes, offset, static_cast<uint32_t>(value));
    put32(bytes, offset + 4, static_cast<uint32_t>(value >> 32u));
}
std::vector<uint8_t> validHeader() {
    std::vector<uint8_t> bytes(NcaHeaderMetadataParser::kHeaderSize, 0);
    bytes[0x200] = 'N'; bytes[0x201] = 'C';
    bytes[0x202] = 'A'; bytes[0x203] = '3';
    bytes[0x204] = 1; // GameCard
    bytes[0x205] = 2; // Control
    bytes[0x206] = 4; // key_generation
    bytes[0x207] = 3; // key_index
    put64(bytes, 0x208, 0x1122334455667788ULL);
    put64(bytes, 0x210, 0x0102030405060708ULL);
    put32(bytes, 0x218, 0xAABBCCDDu);
    put32(bytes, 0x21C, 0x000D0000u);
    bytes[0x220] = 6; // key_generation_2 takes precedence
    bytes[0x221] = 2;
    for (size_t i = 0; i < 16; ++i)
        bytes[0x230 + i] = static_cast<uint8_t>(0x30u + i);
    put32(bytes, 0x240, 1); put32(bytes, 0x244, 9);
    put32(bytes, 0x248, 2); put32(bytes, 0x24C, 0);
    return bytes;
}
}

int main() {
    auto bytes = validHeader();
    NcaHeaderMetadata metadata{};
    assert(NcaHeaderMetadataParser::parsePlaintext(
        bytes.data(), bytes.size(), metadata) == NcaHeaderMetadataError::None);
    assert(metadata.distributionType == 1);
    assert(metadata.contentType == 2);
    assert(metadata.keyGeneration == 6);
    assert(metadata.keyIndex == 3);
    assert(metadata.contentSize == 0x1122334455667788ULL);
    assert(metadata.programId == 0x0102030405060708ULL);
    assert(metadata.contentIndex == 0xAABBCCDDu);
    assert(metadata.sdkAddonVersion == 0x000D0000u);
    assert(metadata.header1SignatureKeyGeneration == 2);
    assert(metadata.rightsId[0] == 0x30 && metadata.rightsId[15] == 0x3F);
    assert(metadata.fsInfo[0].startSector == 1);
    assert(metadata.fsInfo[0].endSector == 9);
    assert(metadata.fsInfo[0].hashSectors == 2);

    NcaHeaderMetadata sentinel{};
    sentinel.programId = 0xDEADBEEF;
    assert(NcaHeaderMetadataParser::parsePlaintext(
        nullptr, bytes.size(), sentinel) == NcaHeaderMetadataError::InvalidInput);
    assert(sentinel.programId == 0xDEADBEEF);
    assert(NcaHeaderMetadataParser::parsePlaintext(
        bytes.data(), bytes.size() - 1, sentinel) ==
        NcaHeaderMetadataError::BufferTooSmall);
    assert(sentinel.programId == 0xDEADBEEF);

    auto invalid = bytes;
    invalid[0x200] = 'X';
    assert(NcaHeaderMetadataParser::parsePlaintext(
        invalid.data(), invalid.size(), sentinel) ==
        NcaHeaderMetadataError::InvalidMagic);
    invalid = bytes;
    invalid[0x202] = 'A';
    invalid[0x203] = '2';
    assert(NcaHeaderMetadataParser::parsePlaintext(
        invalid.data(), invalid.size(), sentinel) ==
        NcaHeaderMetadataError::UnsupportedNcaVersion);
    invalid = bytes;
    invalid[0x204] = 2;
    assert(NcaHeaderMetadataParser::parsePlaintext(
        invalid.data(), invalid.size(), sentinel) ==
        NcaHeaderMetadataError::InvalidDistributionType);
    invalid = bytes;
    invalid[0x205] = 6;
    assert(NcaHeaderMetadataParser::parsePlaintext(
        invalid.data(), invalid.size(), sentinel) ==
        NcaHeaderMetadataError::InvalidContentType);
    assert(sentinel.programId == 0xDEADBEEF);
    return 0;
}
