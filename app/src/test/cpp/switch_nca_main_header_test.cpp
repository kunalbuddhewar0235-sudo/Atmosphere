#include "switch_nca_main_header.h"

#include <array>
#include <cassert>
#include <cstdint>

using namespace peanuts::content;

namespace {

void put32(uint8_t* p, uint32_t value) {
    p[0] = static_cast<uint8_t>(value);
    p[1] = static_cast<uint8_t>(value >> 8u);
    p[2] = static_cast<uint8_t>(value >> 16u);
    p[3] = static_cast<uint8_t>(value >> 24u);
}

void put64(uint8_t* p, uint64_t value) {
    put32(p, static_cast<uint32_t>(value));
    put32(p + 4, static_cast<uint32_t>(value >> 32u));
}

std::array<uint8_t, 0x400> valid() {
    std::array<uint8_t, 0x400> bytes{};
    bytes[0x200] = 'N';
    bytes[0x201] = 'C';
    bytes[0x202] = 'A';
    bytes[0x203] = '3';
    bytes[0x204] = 1;
    bytes[0x205] = 2;
    bytes[0x206] = 4;
    bytes[0x207] = 1;
    put64(bytes.data() + 0x208, 0x4000);
    put64(bytes.data() + 0x210, 0x0102030405060708ull);
    put32(bytes.data() + 0x218, 0x11223344);
    put32(bytes.data() + 0x21C, 0x55667788);
    bytes[0x220] = 7;
    bytes[0x221] = 1;
    for (size_t i = 0; i < 16; ++i)
        bytes[0x230 + i] = static_cast<uint8_t>(i + 1);
    put32(bytes.data() + 0x240, 6);
    put32(bytes.data() + 0x244, 16);
    put32(bytes.data() + 0x248, 1);
    put32(bytes.data() + 0x24C, 0xA1B2C3D4u);
    return bytes;
}

void testValidFieldsAndAllFormatVersions() {
    auto bytes = valid();
    NcaMainHeaderMetadata metadata{};
    const auto result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.ok());
    assert(metadata.formatVersion == 3);
    assert(metadata.distributionType == 1 && metadata.contentType == 2);
    assert(metadata.keyGeneration == 4 && metadata.keyGeneration2 == 7);
    assert(metadata.properKeyGeneration == 7 && metadata.keyIndex == 1);
    assert(metadata.headerSignatureKeyGeneration == 1);
    assert(metadata.contentSize == 0x4000);
    assert(metadata.programId == 0x0102030405060708ull);
    assert(metadata.contentIndex == 0x11223344);
    assert(metadata.sdkAddonVersion == 0x55667788);
    assert(metadata.hasRightsId);
    assert(metadata.rightsId.front() == 1 && metadata.rightsId.back() == 16);
    assert(metadata.sectionCount == 1);
    assert(metadata.fileSystems[0].startSector == 6);
    assert(metadata.fileSystems[0].endSector == 16);
    assert(metadata.fileSystems[0].hashSectors == 1);
    assert(metadata.fileSystems[0].reserved == 0xA1B2C3D4u);

    for (uint8_t version = 0; version < 4; ++version) {
        bytes[0x203] = static_cast<uint8_t>('0' + version);
        NcaMainHeaderMetadata parsed{};
        const auto versionResult = NcaMainHeaderParser::parseDecryptedHeader(
            bytes.data(), bytes.size(), 0x4000, parsed);
        assert(versionResult.ok());
        assert(parsed.formatVersion == version);
    }
}

void testRejectsInvalidInputsAndFields() {
    auto bytes = valid();
    NcaMainHeaderMetadata metadata{};
    metadata.contentSize = 0xBEEF;

    auto result = NcaMainHeaderParser::parseDecryptedHeader(
        nullptr, bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::InvalidBuffer);
    assert(metadata.contentSize == 0xBEEF);

    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size() - 1, 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::BufferTooSmall);

    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0xBFF, metadata);
    assert(result.error == NcaMainHeaderError::EntryTooSmall);

    bytes[0x200] = 'X';
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::InvalidMagic);

    bytes = valid();
    bytes[0x204] = 2;
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::InvalidDistributionType);

    bytes = valid();
    bytes[0x205] = 6;
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::InvalidContentType);

    bytes = valid();
    put64(bytes.data() + 0x208, 0xBFF);
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::InvalidContentSize);

    bytes = valid();
    put64(bytes.data() + 0x208, 0x4001);
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::ContentSizeExceedsEntry);

    bytes = valid();
    bytes[0x221] = 2;
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error ==
           NcaMainHeaderError::UnsupportedHeaderSignatureGeneration);
}

void testRejectsMalformedSectionRangesTransactionally() {
    auto bytes = valid();
    NcaMainHeaderMetadata metadata{};
    metadata.programId = 0xDEADBEEF;

    put32(bytes.data() + 0x240, 0);
    put32(bytes.data() + 0x244, 16);
    auto result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::InvalidSectionRange);
    assert(metadata.programId == 0xDEADBEEF);

    bytes = valid();
    put32(bytes.data() + 0x240, 16);
    put32(bytes.data() + 0x244, 2);
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::InvalidSectionRange);

    bytes = valid();
    put32(bytes.data() + 0x240, 5);
    put32(bytes.data() + 0x244, 16);
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::SectionOverlapsHeader);

    bytes = valid();
    put32(bytes.data() + 0x244, 33);
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::SectionOutOfBounds);

    bytes = valid();
    put32(bytes.data() + 0x250, 15);
    put32(bytes.data() + 0x254, 20);
    result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.error == NcaMainHeaderError::OverlappingSections);
}

void testAllowsNonOverlappingSectionsAndEmptyRightsId() {
    auto bytes = valid();
    put32(bytes.data() + 0x250, 16);
    put32(bytes.data() + 0x254, 20);
    for (size_t i = 0; i < 16; ++i)
        bytes[0x230 + i] = 0;
    NcaMainHeaderMetadata metadata{};
    const auto result = NcaMainHeaderParser::parseDecryptedHeader(
        bytes.data(), bytes.size(), 0x4000, metadata);
    assert(result.ok());
    assert(metadata.sectionCount == 2);
    assert(!metadata.hasRightsId);
}

} // namespace

int main() {
    testValidFieldsAndAllFormatVersions();
    testRejectsInvalidInputsAndFields();
    testRejectsMalformedSectionRangesTransactionally();
    testAllowsNonOverlappingSectionsAndEmptyRightsId();
    return 0;
}
