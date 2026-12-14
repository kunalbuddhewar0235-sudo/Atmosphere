#include "switch_nca_header_metadata.h"

#include <algorithm>
#include <cstring>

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

} // namespace

NcaHeaderMetadataError NcaHeaderMetadataParser::parsePlaintext(
    const uint8_t* bytes, size_t size, NcaHeaderMetadata& output) {
    if (bytes == nullptr) return NcaHeaderMetadataError::InvalidInput;
    if (size < kHeaderSize) return NcaHeaderMetadataError::BufferTooSmall;

    // Atmosphere's NcaHeader::Magic3 and CheckNcaMagic accept NCA3 as the
    // current format. NCA0..NCA2 are explicitly unsupported SDK versions.
    if (std::memcmp(bytes + kMagicOffset, "NCA3", 4) != 0) {
        if (std::memcmp(bytes + kMagicOffset, "NCA0", 4) == 0 ||
            std::memcmp(bytes + kMagicOffset, "NCA1", 4) == 0 ||
            std::memcmp(bytes + kMagicOffset, "NCA2", 4) == 0) {
            return NcaHeaderMetadataError::UnsupportedNcaVersion;
        }
        return NcaHeaderMetadataError::InvalidMagic;
    }

    const uint8_t* const fields = bytes + kHeaderFieldsOffset;
    NcaHeaderMetadata candidate{};
    candidate.distributionType = fields[4];
    candidate.contentType = fields[5];
    if (candidate.distributionType > 1u)
        return NcaHeaderMetadataError::InvalidDistributionType;
    if (candidate.contentType > 5u)
        return NcaHeaderMetadataError::InvalidContentType;

    candidate.keyGeneration = std::max(fields[6], fields[0x20]);
    candidate.keyIndex = fields[7];
    candidate.contentSize = readU64(fields + 0x08);
    candidate.programId = readU64(fields + 0x10);
    candidate.contentIndex = readU32(fields + 0x18);
    candidate.sdkAddonVersion = readU32(fields + 0x1C);
    candidate.header1SignatureKeyGeneration = fields[0x21];
    std::copy_n(bytes + kRightsIdOffset, candidate.rightsId.size(),
                candidate.rightsId.begin());

    for (size_t i = 0; i < candidate.fsInfo.size(); ++i) {
        const uint8_t* const raw =
            bytes + kFsInfoOffset + i * sizeof(NcaHeaderFsInfo);
        candidate.fsInfo[i] = {
            readU32(raw), readU32(raw + 4),
            readU32(raw + 8), readU32(raw + 12)
        };
    }

    // Publish only after the complete fixed-layout header has passed checks.
    output = candidate;
    return NcaHeaderMetadataError::None;
}

} // namespace peanuts::content
