#pragma once

#include "switch_cnmt_reader.h"

#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class CnmtExtendedHeaderError : uint8_t {
    None,
    InvalidInput,
    CnmtLayoutMismatch,
    ExtendedHeaderSizeMismatch,
    UnexpectedExtendedData,
    DeclaredExtendedDataSizeMismatch,
    UnsupportedSystemUpdateVersion,
    SystemUpdateCountOutOfRange,
    InvalidFirmwareVariationFlag,
    LayoutOutOfBounds,
};

struct CnmtExtendedMetadataSummary {
    uint8_t contentMetaType = 0;
    bool recognizedType = false;
    bool extendedHeaderValidated = false;
    bool extendedDataSizeValidated = false;
    bool nestedExtendedDataValidated = false;
    bool extendedDataOpaque = false;

    uint64_t applicationId = 0;
    uint64_t patchId = 0;
    uint64_t dataPatchId = 0;
    uint32_t requiredSystemVersion = 0;
    uint32_t requiredApplicationVersion = 0;
    uint8_t contentAccessibilities = 0;
    uint32_t declaredExtendedDataSize = 0;

    uint32_t systemUpdateDataVersion = 0;
    uint32_t firmwareVariationCount = 0;
    uint32_t firmwareVariationMetaCount = 0;
};

struct CnmtExtendedHeaderResult {
    CnmtExtendedHeaderError error = CnmtExtendedHeaderError::None;
    bool ok() const { return error == CnmtExtendedHeaderError::None; }
};

// Validates known packaged-CNMT extended-header layouts and their declared
// extended-data byte ranges. SystemUpdate version 1/2 variation tables receive
// full count/extent validation. Patch/Delta nested records remain opaque in
// this phase, but their declared byte ranges must match exactly.
class CnmtExtendedHeaderReader {
public:
    static constexpr uint8_t kSystemUpdate = 0x03;
    static constexpr uint8_t kApplication = 0x80;
    static constexpr uint8_t kPatch = 0x81;
    static constexpr uint8_t kAddOnContent = 0x82;
    static constexpr uint8_t kDelta = 0x83;
    static constexpr uint8_t kDataPatch = 0x84;

    static constexpr size_t kPackagedHeaderSize = CnmtReader::kHeaderSize;
    static constexpr size_t kDigestSize = CnmtReader::kDigestSize;
    static constexpr size_t kApplicationHeaderSize = 0x10;
    static constexpr size_t kPatchHeaderSize = 0x18;
    static constexpr size_t kAddOnContentHeaderSize = 0x18;
    static constexpr size_t kDeltaHeaderSize = 0x10;
    static constexpr size_t kSystemUpdateHeaderSize = 0x04;
    static constexpr size_t kSystemUpdateDataHeaderSize = 0x08;
    static constexpr size_t kFirmwareVariationIdSize = 0x04;
    static constexpr size_t kFirmwareVariationInfoSize = 0x20;
    static constexpr size_t kContentMetaInfoSize = CnmtReader::kContentMetaInfoSize;
    static constexpr uint32_t kMaximumFirmwareVariationCount = 4096;
    static constexpr uint32_t kMaximumVariationMetaCount = 4096;

    static CnmtExtendedHeaderResult parse(
        const uint8_t* bytes, size_t size,
        const CnmtSummary& parsedCnmt,
        CnmtExtendedMetadataSummary& output);
};

} // namespace peanuts::content
