#include "switch_nca_header_validation.h"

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

NcaHeaderValidationResult failure(NcaHeaderValidationError error) {
    NcaHeaderValidationResult result{};
    result.error = error;
    return result;
}

} // namespace

NcaHeaderValidationResult NcaHeaderValidator::validateDecryptedHeader(
    const uint8_t* bytes, size_t size, uint64_t enclosingNcaSize) {
    if (bytes == nullptr) return failure(NcaHeaderValidationError::InvalidBuffer);
    if (size < kMainHeaderSize)
        return failure(NcaHeaderValidationError::BufferTooSmall);

    // Atmosphere's NcaHeader places the NCA3 magic at 0x200. Earlier NCA0-2
    // values are intentionally rejected as deprecated by NcaReader.
    if (bytes[0x200] != 'N' || bytes[0x201] != 'C' ||
        bytes[0x202] != 'A' || bytes[0x203] != '3')
        return failure(NcaHeaderValidationError::InvalidMagic);

    const uint8_t distributionType = bytes[0x204];
    const uint8_t contentType = bytes[0x205];
    if (distributionType > 1)
        return failure(NcaHeaderValidationError::UnsupportedDistributionType);
    if (contentType > 5)
        return failure(NcaHeaderValidationError::UnsupportedContentType);

    const uint64_t contentSize = readU64(bytes + 0x208);
    if (contentSize == 0 || contentSize > enclosingNcaSize)
        return failure(NcaHeaderValidationError::InvalidContentSize);

    NcaHeaderValidationResult result{};
    result.metadata.distributionType = distributionType;
    result.metadata.contentType = contentType;
    result.metadata.keyGeneration = bytes[0x206];
    result.metadata.keyIndex = bytes[0x207];
    result.metadata.contentSize = contentSize;
    result.metadata.programId = readU64(bytes + 0x210);
    result.metadata.contentIndex = readU32(bytes + 0x218);
    result.metadata.sdkAddonVersion = readU32(bytes + 0x21C);
    return result;
}

} // namespace peanuts::content
