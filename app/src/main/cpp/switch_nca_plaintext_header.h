#pragma once
#include <array>
#include <cstddef>
#include <cstdint>
namespace peanuts::content {
enum class NcaPlaintextHeaderError : uint8_t {
    None, InvalidSource, HeaderTooSmall, NcaEntryTooSmall, InvalidMagic,
    InvalidDistributionType, InvalidContentType, ContentSizeOutOfBounds,
    InvalidSectionRange,
};
struct NcaSectionInfo {
    uint32_t startSector = 0;
    uint32_t endSector = 0;
    uint32_t hashSectors = 0;
};
struct NcaPlaintextHeaderView {
    uint8_t magicVersion = 0;
    uint8_t distributionType = 0;
    uint8_t contentType = 0;
    uint8_t keyGeneration = 0;
    uint8_t keyIndex = 0;
    uint8_t header1SignatureKeyGeneration = 0;
    uint64_t contentSize = 0;
    uint64_t programId = 0;
    uint32_t contentIndex = 0;
    uint32_t sdkAddonVersion = 0;
    std::array<uint8_t, 16> rightsId{};
    std::array<NcaSectionInfo, 4> sections{};
};
// Structural parser only: input must already be decrypted plaintext.
class NcaPlaintextHeaderParser {
public:
    static constexpr size_t kHeaderSize = 0x400;
    static constexpr size_t kMinimumNcaEntrySize = 0xC00;
    static constexpr size_t kSectionCount = 4;
    static constexpr size_t kSectorSize = 0x200;
    static NcaPlaintextHeaderError parse(
        const uint8_t* plaintextHeader, size_t availableBytes,
        uint64_t ncaEntrySize, NcaPlaintextHeaderView& output);
};
} // namespace peanuts::content
