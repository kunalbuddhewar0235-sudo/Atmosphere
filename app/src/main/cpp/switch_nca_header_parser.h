#pragma once

#include <array>
#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class NcaHeaderParseError : uint8_t {
    None,
    InvalidSource,
    HeaderTooSmall,
    EntryTooSmall,
    InvalidMagic,
    InvalidDistributionType,
    InvalidContentType,
    InvalidKeyIndex,
    UnsupportedHeaderSignatureGeneration,
    ContentSizeOutOfRange,
    InvalidSectionRange,
    SectionOutOfBounds,
    OverlappingSections,
};

struct NcaSectionRange {
    uint32_t startSector = 0;
    uint32_t endSector = 0;
    uint32_t hashSectors = 0;
    uint64_t offsetBytes = 0;
    uint64_t sizeBytes = 0;
};

struct NcaHeaderMetadata {
    uint8_t distributionType = 0;
    uint8_t contentType = 0;
    uint8_t keyGeneration = 0;
    uint8_t keyIndex = 0;
    uint64_t contentSize = 0;
    uint64_t programId = 0;
    uint32_t contentIndex = 0;
    uint32_t sdkAddonVersion = 0;
    uint8_t keyGeneration2 = 0;
    uint8_t headerSignatureKeyGeneration = 0;
    std::array<uint8_t, 16> rightsId{};
    bool hasRightsId = false;
    std::array<NcaSectionRange, 4> sections{};
    size_t sectionCount = 0;
};

struct NcaHeaderParseResult {
    NcaHeaderParseError error = NcaHeaderParseError::None;
    size_t sectionIndex = 0;

    bool ok() const { return error == NcaHeaderParseError::None; }
};

// Parses only the 0x400-byte main header after an independent, verified
// decryption stage has supplied plaintext. This class never handles keys,
// performs AES-XTS, verifies RSA signatures, or authenticates the header.
class NcaHeaderParser {
public:
    static constexpr size_t kMainHeaderSize = 0x400;
    static constexpr size_t kMagicOffset = 0x200;
    static constexpr size_t kRightsIdOffset = 0x230;
    static constexpr size_t kFsInfoOffset = 0x240;
    static constexpr size_t kFsInfoEntrySize = 0x10;
    static constexpr size_t kMaximumSections = 4;
    static constexpr uint64_t kSectorSize = 0x200;
    static constexpr uint64_t kEncryptedHeaderRegionSize = 0xC00;
    static constexpr uint8_t kKeyIndexZeroKey = 0xFF;
    static constexpr uint8_t kKeyAreaEncryptionKeyCount = 3;
    static constexpr uint8_t kMaximumHeaderSignatureGeneration = 1;

    static NcaHeaderParseResult parseDecryptedMainHeader(
        const uint8_t* plaintext, size_t plaintextSize,
        uint64_t ncaEntrySize, NcaHeaderMetadata& output);
};

} // namespace peanuts::content
