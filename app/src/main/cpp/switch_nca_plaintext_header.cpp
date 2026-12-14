#include "switch_nca_plaintext_header.h"
#include <algorithm>
namespace peanuts::content {
namespace {
uint32_t readU32(const uint8_t* b) {
    return static_cast<uint32_t>(b[0]) |
           (static_cast<uint32_t>(b[1]) << 8u) |
           (static_cast<uint32_t>(b[2]) << 16u) |
           (static_cast<uint32_t>(b[3]) << 24u);
}
uint64_t readU64(const uint8_t* b) {
    return static_cast<uint64_t>(readU32(b)) |
           (static_cast<uint64_t>(readU32(b + 4)) << 32u);
}
}
NcaPlaintextHeaderError NcaPlaintextHeaderParser::parse(
    const uint8_t* plaintextHeader, size_t availableBytes,
    uint64_t ncaEntrySize, NcaPlaintextHeaderView& output) {
    if (!plaintextHeader) return NcaPlaintextHeaderError::InvalidSource;
    if (availableBytes < kHeaderSize) return NcaPlaintextHeaderError::HeaderTooSmall;
    if (ncaEntrySize < kMinimumNcaEntrySize) return NcaPlaintextHeaderError::NcaEntryTooSmall;
    if (plaintextHeader[0x200] != 'N' || plaintextHeader[0x201] != 'C' ||
        plaintextHeader[0x202] != 'A' || plaintextHeader[0x203] < '0' ||
        plaintextHeader[0x203] > '3')
        return NcaPlaintextHeaderError::InvalidMagic;

    NcaPlaintextHeaderView candidate{};
    candidate.magicVersion = static_cast<uint8_t>(plaintextHeader[0x203] - '0');
    candidate.distributionType = plaintextHeader[0x204];
    candidate.contentType = plaintextHeader[0x205];
    candidate.keyGeneration = std::max(plaintextHeader[0x206], plaintextHeader[0x220]);
    candidate.keyIndex = plaintextHeader[0x207];
    candidate.contentSize = readU64(plaintextHeader + 0x208);
    candidate.programId = readU64(plaintextHeader + 0x210);
    candidate.contentIndex = readU32(plaintextHeader + 0x218);
    candidate.sdkAddonVersion = readU32(plaintextHeader + 0x21C);
    candidate.header1SignatureKeyGeneration = plaintextHeader[0x221];

    if (candidate.distributionType > 1u)
        return NcaPlaintextHeaderError::InvalidDistributionType;
    if (candidate.contentType > 5u)
        return NcaPlaintextHeaderError::InvalidContentType;
    if (candidate.contentSize > ncaEntrySize)
        return NcaPlaintextHeaderError::ContentSizeOutOfBounds;

    std::copy_n(plaintextHeader + 0x230, candidate.rightsId.size(),
                candidate.rightsId.begin());
    for (size_t i = 0; i < kSectionCount; ++i) {
        const size_t offset = 0x240 + i * 0x10;
        auto& section = candidate.sections[i];
        section.startSector = readU32(plaintextHeader + offset);
        section.endSector = readU32(plaintextHeader + offset + 4);
        section.hashSectors = readU32(plaintextHeader + offset + 8);
        if (section.startSector > section.endSector)
            return NcaPlaintextHeaderError::InvalidSectionRange;
    }
    output = candidate;
    return NcaPlaintextHeaderError::None;
}
} // namespace peanuts::content
