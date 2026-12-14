#pragma once

#include <array>
#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class NcaHeaderMetadataError : uint8_t {
    None,
    InvalidInput,
    BufferTooSmall,
    InvalidMagic,
    UnsupportedNcaVersion,
    InvalidDistributionType,
    InvalidContentType,
};

struct NcaHeaderFsInfo {
    uint32_t startSector = 0;
    uint32_t endSector = 0;
    uint32_t hashSectors = 0;
    uint32_t reserved = 0;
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
    uint8_t header1SignatureKeyGeneration = 0;
    std::array<uint8_t, 16> rightsId{};
    std::array<NcaHeaderFsInfo, 4> fsInfo{};
};

// Parses an already-plaintext 0x400-byte NCA main header. It does not
// decrypt encrypted headers, verify signatures, derive keys, or validate
// section-header/hash/encryption semantics.
class NcaHeaderMetadataParser {
public:
    static constexpr size_t kHeaderSize = 0x400;
    static constexpr size_t kHeaderFieldsOffset = 0x200;
    static constexpr size_t kMagicOffset = 0x200;
    static constexpr size_t kRightsIdOffset = 0x230;
    static constexpr size_t kFsInfoOffset = 0x240;

    static NcaHeaderMetadataError parsePlaintext(
        const uint8_t* bytes, size_t size, NcaHeaderMetadata& output);
};

} // namespace peanuts::content
