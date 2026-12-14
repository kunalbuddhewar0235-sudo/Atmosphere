#include "switch_nca_header_parser.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <vector>

using peanuts::content::NcaHeaderMetadata;
using peanuts::content::NcaHeaderParseError;
using peanuts::content::NcaHeaderParser;

namespace {
void writeU32(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    bytes[offset] = static_cast<uint8_t>(value);
    bytes[offset + 1] = static_cast<uint8_t>(value >> 8u);
    bytes[offset + 2] = static_cast<uint8_t>(value >> 16u);
    bytes[offset + 3] = static_cast<uint8_t>(value >> 24u);
}
void writeU64(std::vector<uint8_t>& bytes, size_t offset, uint64_t value) {
    writeU32(bytes, offset, static_cast<uint32_t>(value));
    writeU32(bytes, offset + 4, static_cast<uint32_t>(value >> 32u));
}
std::vector<uint8_t> validHeader() {
    std::vector<uint8_t> bytes(NcaHeaderParser::kMainHeaderSize, 0);
    bytes[0x200] = 'N'; bytes[0x201] = 'C';
    bytes[0x202] = 'A'; bytes[0x203] = '3';
    bytes[0x204] = 0; // Download distribution
    bytes[0x205] = 0; // Program content
    bytes[0x207] = 0; // Application key area
    writeU64(bytes, 0x208, 0x4000);
    writeU64(bytes, 0x210, 0x0100000000001000ull);
    writeU32(bytes, 0x218, 7);
    writeU32(bytes, 0x21C, 0x000B0000);
    // Two non-overlapping sections, using the documented 0x200-byte sectors.
    writeU32(bytes, 0x240, 6); writeU32(bytes, 0x244, 10);
    writeU32(bytes, 0x248, 1);
    writeU32(bytes, 0x250, 12); writeU32(bytes, 0x254, 16);
    bytes[0x230] = 0xA5; // Non-zero rights ID is reported, never resolved.
    return bytes;
}
}

int main() {
    auto bytes = validHeader();
    NcaHeaderMetadata output{};
    auto result = NcaHeaderParser::parseDecryptedMainHeader(
        bytes.data(), bytes.size(), 0x4000, output);
    assert(result.ok());
    assert(output.contentSize == 0x4000);
    assert(output.programId == 0x0100000000001000ull);
    assert(output.contentIndex == 7);
    assert(output.sectionCount == 2);
    assert(output.sections[0].offsetBytes == 0xC00);
    assert(output.sections[0].sizeBytes == 0x800);
    assert(output.sections[1].offsetBytes == 0x1800);
    assert(output.hasRightsId);

    assert(NcaHeaderParser::parseDecryptedMainHeader(
        nullptr, bytes.size(), 0x4000, output).error ==
        NcaHeaderParseError::InvalidSource);
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bytes.data(), 0x3FF, 0x4000, output).error ==
        NcaHeaderParseError::HeaderTooSmall);
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bytes.data(), bytes.size(), 0xBFF, output).error ==
        NcaHeaderParseError::EntryTooSmall);

    auto bad = bytes; bad[0x203] = '2';
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::InvalidMagic);
    bad = bytes; bad[0x204] = 2;
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::InvalidDistributionType);
    bad = bytes; bad[0x205] = 6;
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::InvalidContentType);
    bad = bytes; bad[0x207] = 3;
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::InvalidKeyIndex);
    bad = bytes; bad[0x221] = 2;
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::UnsupportedHeaderSignatureGeneration);
    bad = bytes; writeU64(bad, 0x208, 0x5000);
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::ContentSizeOutOfRange);
    bad = bytes; writeU64(bad, 0x208, 0x800);
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::ContentSizeOutOfRange);
    bad = bytes; writeU32(bad, 0x244, 0);
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::InvalidSectionRange);
    bad = bytes; writeU32(bad, 0x244, 0x100);
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::SectionOutOfBounds);
    bad = bytes; writeU32(bad, 0x250, 8); writeU32(bad, 0x254, 14);
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).error ==
        NcaHeaderParseError::OverlappingSections);

    // Invalid input must not partially overwrite a previous valid result.
    NcaHeaderMetadata preserved = output;
    bad = bytes; bad[0x203] = '0';
    assert(!NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).ok());
    assert(output.contentSize == preserved.contentSize);
    assert(output.programId == preserved.programId);
    assert(output.sectionCount == preserved.sectionCount);

    // All-zero rights ID remains distinguishable from external-rights content.
    bad = bytes;
    for (size_t i = 0; i < 16; ++i) bad[0x230 + i] = 0;
    assert(NcaHeaderParser::parseDecryptedMainHeader(
        bad.data(), bad.size(), 0x4000, output).ok());
    assert(!output.hasRightsId);

    return 0;
}
