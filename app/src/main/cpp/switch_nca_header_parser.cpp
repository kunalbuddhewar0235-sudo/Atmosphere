#include "switch_nca_header_parser.h"

namespace peanuts::content {
namespace {

uint32_t readU32(const uint8_t* bytes) {
    return static_cast<uint32_t>(bytes[0]) |
           (static_cast<uint32_t>(bytes[1]) << 8u) |
           (static_cast<uint32_t>(bytes[2]) << 16u) |
           (static_cast<uint32_t>(bytes[3]) << 24u);
}

uint64_t readU64(const uint8_t* bytes) {
    return static_cast<uint64_t>(readU32(bytes)) |
           (static_cast<uint64_t>(readU32(bytes + 4)) << 32u);
}

bool isZeroRightsId(const std::array<uint8_t, 16>& rightsId) {
    for (const uint8_t value : rightsId) {
        if (value != 0) return false;
    }
    return true;
}

} // namespace

NcaHeaderParseResult NcaHeaderParser::parseDecryptedMainHeader(
    const uint8_t* plaintext, size_t plaintextSize,
    uint64_t ncaEntrySize, NcaHeaderMetadata& output) {
    if (plaintext == nullptr)
        return {NcaHeaderParseError::InvalidSource, 0};
    if (plaintextSize < kMainHeaderSize)
        return {NcaHeaderParseError::HeaderTooSmall, 0};
    if (ncaEntrySize < kEncryptedHeaderRegionSize)
        return {NcaHeaderParseError::EntryTooSmall, 0};

    const uint8_t* const magic = plaintext + kMagicOffset;
    if (magic[0] != 'N' || magic[1] != 'C' ||
        magic[2] != 'A' || magic[3] != '3')
        return {NcaHeaderParseError::InvalidMagic, 0};

    NcaHeaderMetadata candidate{};
    candidate.distributionType = plaintext[0x204];
    candidate.contentType = plaintext[0x205];
    candidate.keyGeneration = plaintext[0x206];
    candidate.keyIndex = plaintext[0x207];
    candidate.contentSize = readU64(plaintext + 0x208);
    candidate.programId = readU64(plaintext + 0x210);
    candidate.contentIndex = readU32(plaintext + 0x218);
    candidate.sdkAddonVersion = readU32(plaintext + 0x21C);
    candidate.keyGeneration2 = plaintext[0x220];
    candidate.headerSignatureKeyGeneration = plaintext[0x221];

    if (candidate.distributionType > 1u)
        return {NcaHeaderParseError::InvalidDistributionType, 0};
    if (candidate.contentType > 5u)
        return {NcaHeaderParseError::InvalidContentType, 0};
    if (candidate.keyIndex >= kKeyAreaEncryptionKeyCount &&
        candidate.keyIndex != kKeyIndexZeroKey)
        return {NcaHeaderParseError::InvalidKeyIndex, 0};
    if (candidate.headerSignatureKeyGeneration >
        kMaximumHeaderSignatureGeneration)
        return {NcaHeaderParseError::UnsupportedHeaderSignatureGeneration, 0};
    if (candidate.contentSize < kEncryptedHeaderRegionSize ||
        candidate.contentSize > ncaEntrySize)
        return {NcaHeaderParseError::ContentSizeOutOfRange, 0};

    for (size_t i = 0; i < candidate.rightsId.size(); ++i)
        candidate.rightsId[i] = plaintext[kRightsIdOffset + i];
    candidate.hasRightsId = !isZeroRightsId(candidate.rightsId);

    for (size_t i = 0; i < kMaximumSections; ++i) {
        const uint8_t* const info =
            plaintext + kFsInfoOffset + i * kFsInfoEntrySize;
        const uint32_t startSector = readU32(info);
        const uint32_t endSector = readU32(info + 4);
        const uint32_t hashSectors = readU32(info + 8);

        if (startSector == 0 && endSector == 0) continue;
        if (startSector == 0 || endSector == 0 || startSector >= endSector)
            return {NcaHeaderParseError::InvalidSectionRange, i};

        NcaSectionRange section{};
        section.startSector = startSector;
        section.endSector = endSector;
        section.hashSectors = hashSectors;
        section.offsetBytes = static_cast<uint64_t>(startSector) * kSectorSize;
        const uint64_t endBytes = static_cast<uint64_t>(endSector) * kSectorSize;
        section.sizeBytes = endBytes - section.offsetBytes;
        if (endBytes > candidate.contentSize || endBytes > ncaEntrySize)
            return {NcaHeaderParseError::SectionOutOfBounds, i};
        candidate.sections[candidate.sectionCount++] = section;
    }

    for (size_t i = 0; i < candidate.sectionCount; ++i) {
        const auto& lhs = candidate.sections[i];
        const uint64_t lhsEnd = lhs.offsetBytes + lhs.sizeBytes;
        for (size_t j = i + 1; j < candidate.sectionCount; ++j) {
            const auto& rhs = candidate.sections[j];
            const uint64_t rhsEnd = rhs.offsetBytes + rhs.sizeBytes;
            if (lhs.offsetBytes < rhsEnd && rhs.offsetBytes < lhsEnd)
                return {NcaHeaderParseError::OverlappingSections, j};
        }
    }

    // Publish only after every scalar field and all four section slots pass.
    output = candidate;
    return {NcaHeaderParseError::None, 0};
}

} // namespace peanuts::content
