#include "switch_nca_main_header.h"

#include <algorithm>

namespace peanuts::content {
namespace {

uint32_t readU32(const uint8_t* p) {
    return static_cast<uint32_t>(p[0]) |
           (static_cast<uint32_t>(p[1]) << 8u) |
           (static_cast<uint32_t>(p[2]) << 16u) |
           (static_cast<uint32_t>(p[3]) << 24u);
}

uint64_t readU64(const uint8_t* p) {
    return static_cast<uint64_t>(readU32(p)) |
           (static_cast<uint64_t>(readU32(p + 4)) << 32u);
}

int ncaFormatVersion(const uint8_t* magic) {
    static constexpr uint8_t magics[4][4] = {
        {'N', 'C', 'A', '0'},
        {'N', 'C', 'A', '1'},
        {'N', 'C', 'A', '2'},
        {'N', 'C', 'A', '3'},
    };
    for (int version = 0; version < 4; ++version) {
        bool match = true;
        for (size_t i = 0; i < 4; ++i)
            match = match && magic[i] == magics[version][i];
        if (match) return version;
    }
    return -1;
}

bool hasNonzeroRightsId(const std::array<uint8_t, 16>& rightsId) {
    for (const uint8_t value : rightsId) {
        if (value != 0) return true;
    }
    return false;
}

} // namespace

NcaMainHeaderParseResult NcaMainHeaderParser::parseDecryptedHeader(
    const uint8_t* header, size_t headerSize,
    uint64_t ncaEntrySize, NcaMainHeaderMetadata& output) {
    if (header == nullptr) return {NcaMainHeaderError::InvalidBuffer};
    if (headerSize < kMainHeaderSize)
        return {NcaMainHeaderError::BufferTooSmall};
    if (ncaEntrySize < kEncryptedHeaderRegionSize)
        return {NcaMainHeaderError::EntryTooSmall};

    const int version = ncaFormatVersion(header + kMagicOffset);
    if (version < 0) return {NcaMainHeaderError::InvalidMagic};

    const uint8_t distribution = header[0x204];
    if (distribution > 1u)
        return {NcaMainHeaderError::InvalidDistributionType};

    const uint8_t contentType = header[0x205];
    if (contentType > 5u)
        return {NcaMainHeaderError::InvalidContentType};

    const uint64_t contentSize = readU64(header + 0x208);
    if (contentSize < kEncryptedHeaderRegionSize)
        return {NcaMainHeaderError::InvalidContentSize};
    if (contentSize > ncaEntrySize)
        return {NcaMainHeaderError::ContentSizeExceedsEntry};

    const uint8_t headerSignatureKeyGeneration = header[0x221];
    if (headerSignatureKeyGeneration > kMaximumHeaderSignatureKeyGeneration)
        return {NcaMainHeaderError::UnsupportedHeaderSignatureGeneration};

    NcaMainHeaderMetadata candidate{};
    candidate.formatVersion = static_cast<uint8_t>(version);
    candidate.distributionType = distribution;
    candidate.contentType = contentType;
    candidate.keyGeneration = header[0x206];
    candidate.keyIndex = header[0x207];
    candidate.contentSize = contentSize;
    candidate.programId = readU64(header + 0x210);
    candidate.contentIndex = readU32(header + 0x218);
    candidate.sdkAddonVersion = readU32(header + 0x21C);
    candidate.keyGeneration2 = header[0x220];
    candidate.properKeyGeneration =
        std::max(candidate.keyGeneration, candidate.keyGeneration2);
    candidate.headerSignatureKeyGeneration = headerSignatureKeyGeneration;

    for (size_t i = 0; i < candidate.rightsId.size(); ++i)
        candidate.rightsId[i] = header[kRightsIdOffset + i];
    candidate.hasRightsId = hasNonzeroRightsId(candidate.rightsId);

    for (size_t i = 0; i < candidate.fileSystems.size(); ++i) {
        const uint8_t* const raw =
            header + kFileSystemInfoOffset + i * 0x10u;
        NcaFileSystemInfo info{
            readU32(raw),
            readU32(raw + 4),
            readU32(raw + 8),
            readU32(raw + 12),
        };

        if (info.startSector == 0 && info.endSector == 0) {
            candidate.fileSystems[i] = info;
            continue;
        }
        if (info.startSector == 0 || info.endSector == 0 ||
            info.startSector >= info.endSector) {
            return {NcaMainHeaderError::InvalidSectionRange};
        }
        // FsEntry offsets are absolute NCA-file sectors. The first 0xC00
        // bytes (six 0x200-byte sectors) contain the encrypted NCA header
        // and four section FsHeaders; no content section may alias them.
        if (info.startSector < kHeaderSectorCount)
            return {NcaMainHeaderError::SectionOverlapsHeader};

        const uint64_t endBytes =
            static_cast<uint64_t>(info.endSector) * kSectorSize;
        if (endBytes > candidate.contentSize || endBytes > ncaEntrySize)
            return {NcaMainHeaderError::SectionOutOfBounds};

        candidate.fileSystems[i] = info;
        ++candidate.sectionCount;
    }

    // FsInfo sector ranges use an exclusive end. Reject overlap before
    // publishing any metadata so two sections cannot alias the same bytes.
    for (size_t i = 0; i < candidate.fileSystems.size(); ++i) {
        const auto& lhs = candidate.fileSystems[i];
        if (lhs.startSector == 0 && lhs.endSector == 0) continue;
        for (size_t j = i + 1; j < candidate.fileSystems.size(); ++j) {
            const auto& rhs = candidate.fileSystems[j];
            if (rhs.startSector == 0 && rhs.endSector == 0) continue;
            if (lhs.startSector < rhs.endSector &&
                rhs.startSector < lhs.endSector) {
                return {NcaMainHeaderError::OverlappingSections};
            }
        }
    }

    output = candidate;
    return {NcaMainHeaderError::None};
}

} // namespace peanuts::content
