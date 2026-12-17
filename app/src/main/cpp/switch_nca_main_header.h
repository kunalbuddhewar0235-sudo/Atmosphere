#pragma once

#include <array>
#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class NcaMainHeaderError : uint8_t {
    None,
    InvalidBuffer,
    BufferTooSmall,
    EntryTooSmall,
    InvalidMagic,
    InvalidDistributionType,
    InvalidContentType,
    InvalidContentSize,
    ContentSizeExceedsEntry,
    UnsupportedHeaderSignatureGeneration,
    InvalidSectionRange,
    SectionOverlapsHeader,
    SectionOutOfBounds,
    OverlappingSections,
};

struct NcaFileSystemInfo {
    uint32_t startSector = 0;
    uint32_t endSector = 0;
    uint32_t hashSectors = 0;
    uint32_t reserved = 0;
};

struct NcaMainHeaderMetadata {
    uint8_t formatVersion = 0;
    uint8_t distributionType = 0;
    uint8_t contentType = 0;
    uint8_t keyGeneration = 0;
    uint8_t keyGeneration2 = 0;
    uint8_t properKeyGeneration = 0;
    uint8_t keyIndex = 0;
    uint8_t headerSignatureKeyGeneration = 0;
    uint64_t contentSize = 0;
    uint64_t programId = 0;
    uint32_t contentIndex = 0;
    uint32_t sdkAddonVersion = 0;
    bool hasRightsId = false;
    size_t sectionCount = 0;
    std::array<uint8_t, 16> rightsId{};
    std::array<NcaFileSystemInfo, 4> fileSystems{};
};

struct NcaMainHeaderParseResult {
    NcaMainHeaderError error = NcaMainHeaderError::None;
    bool ok() const { return error == NcaMainHeaderError::None; }
};

// Parses a decrypted NCA main header. Decryption and Sign1 verification are
// separate operations; a successful parse is structural validation only.
class NcaMainHeaderParser {
public:
    static constexpr size_t kMainHeaderSize = 0x400;
    static constexpr size_t kEncryptedHeaderRegionSize = 0xC00;
    static constexpr size_t kSectorSize = 0x200;
    static constexpr size_t kHeaderSectorCount = kEncryptedHeaderRegionSize / kSectorSize;
    static constexpr size_t kMagicOffset = 0x200;
    static constexpr size_t kRightsIdOffset = 0x230;
    static constexpr size_t kFileSystemInfoOffset = 0x240;
    static constexpr uint8_t kMaximumHeaderSignatureKeyGeneration = 1;

    static NcaMainHeaderParseResult parseDecryptedHeader(
        const uint8_t* decryptedHeader,
        size_t headerSize,
        uint64_t ncaEntrySize,
        NcaMainHeaderMetadata& output);
};

} // namespace peanuts::content
