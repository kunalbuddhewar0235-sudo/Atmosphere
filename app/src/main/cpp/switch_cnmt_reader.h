#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <vector>

namespace peanuts::content {

enum class CnmtError : uint8_t {
    None,
    InvalidInput,
    FileTooLarge,
    HeaderTooSmall,
    CountOutOfRange,
    LayoutOutOfBounds,
    AllocationFailure,
    OutputCapacityTooSmall,
};

struct CnmtContentRecord {
    std::array<uint8_t, 32> hash{};
    std::array<uint8_t, 16> contentId{};
    uint64_t size = 0; // CNMT 15.0+ stores this as an unsigned little-endian u40.
    uint8_t attributes = 0;
    uint8_t contentType = 0;
    uint8_t idOffset = 0;
};

struct CnmtContentMetaRecord {
    uint64_t id = 0;
    uint32_t version = 0;
    uint8_t contentMetaType = 0;
    uint8_t attributes = 0;
};

struct CnmtSummary {
    uint64_t titleId = 0;
    uint32_t version = 0;
    uint8_t contentMetaType = 0;
    uint8_t platform = 0;
    uint16_t extendedHeaderSize = 0;
    uint8_t attributes = 0;
    uint32_t requiredDownloadSystemVersion = 0;
    size_t contentCount = 0;
    size_t contentMetaCount = 0;
    size_t opaqueExtendedDataBytes = 0;
    bool trailingDigestPresent = false;
    // False for production CNMT: its embedded digest is copied from the
    // development counterpart and is not a retail self-check. NCA Sign1 and
    // the section hash tree authenticate the production bytes separately.
    bool trailingDigestVerified = false;
};

struct CnmtParseResult {
    CnmtError error = CnmtError::None;
    bool ok() const { return error == CnmtError::None; }
};

// Bounded structural parser for a plaintext CNMT body. It does not decrypt an
// NCA, parse encrypted section data, interpret type-specific extended data,
// verify the trailing SHA-256 digest, resolve tickets/rights, or load a title.
class CnmtReader {
public:
    static constexpr size_t kHeaderSize = 0x20;
    static constexpr size_t kPackagedContentInfoSize = 0x38;
    static constexpr size_t kContentMetaInfoSize = 0x10;
    static constexpr size_t kDigestSize = 0x20;
    static constexpr size_t kMaximumFileSize = 16u * 1024u * 1024u;
    static constexpr uint16_t kMaximumRecordCount = 4096;

    static CnmtParseResult parse(
        const uint8_t* bytes, size_t size, CnmtSummary& summary,
        std::vector<CnmtContentRecord>& contents,
        std::vector<CnmtContentMetaRecord>& contentMeta);
};

} // namespace peanuts::content
