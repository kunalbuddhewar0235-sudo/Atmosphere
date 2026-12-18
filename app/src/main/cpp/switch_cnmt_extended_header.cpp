#include "switch_cnmt_extended_header.h"
#include "switch_cnmt_patch_extended_data.h"

namespace peanuts::content {
namespace {

uint16_t read16(const uint8_t* bytes) {
    return static_cast<uint16_t>(bytes[0]) |
           static_cast<uint16_t>(static_cast<uint16_t>(bytes[1]) << 8u);
}

uint32_t read32(const uint8_t* bytes) {
    return static_cast<uint32_t>(bytes[0]) |
           (static_cast<uint32_t>(bytes[1]) << 8u) |
           (static_cast<uint32_t>(bytes[2]) << 16u) |
           (static_cast<uint32_t>(bytes[3]) << 24u);
}

uint64_t read64(const uint8_t* bytes) {
    return static_cast<uint64_t>(read32(bytes)) |
           (static_cast<uint64_t>(read32(bytes + 4)) << 32u);
}

bool checkedAdd(size_t lhs, size_t rhs, size_t& output) {
    if (rhs > static_cast<size_t>(-1) - lhs)
        return false;
    output = lhs + rhs;
    return true;
}

bool checkedMultiply(size_t lhs, size_t rhs, size_t& output) {
    if (rhs != 0 && lhs > static_cast<size_t>(-1) / rhs)
        return false;
    output = lhs * rhs;
    return true;
}

bool calculateRecordsEnd(
    const CnmtSummary& summary, size_t& dataOffset) {
    size_t contentOffset = 0;
    if (!checkedAdd(CnmtExtendedHeaderReader::kPackagedHeaderSize,
                    summary.extendedHeaderSize, contentOffset)) {
        return false;
    }

    size_t contentBytes = 0;
    if (!checkedMultiply(summary.contentCount,
                         CnmtReader::kPackagedContentInfoSize,
                         contentBytes)) {
        return false;
    }

    size_t metaOffset = 0;
    if (!checkedAdd(contentOffset, contentBytes, metaOffset))
        return false;

    size_t metaBytes = 0;
    if (!checkedMultiply(summary.contentMetaCount,
                         CnmtExtendedHeaderReader::kContentMetaInfoSize,
                         metaBytes)) {
        return false;
    }
    return checkedAdd(metaOffset, metaBytes, dataOffset);
}

CnmtExtendedHeaderResult validateDeclaredDataSize(
    uint32_t declaredSize, size_t actualSize,
    CnmtExtendedMetadataSummary& output) {
    output.declaredExtendedDataSize = declaredSize;
    if (static_cast<uint64_t>(declaredSize) !=
        static_cast<uint64_t>(actualSize)) {
        return {CnmtExtendedHeaderError::DeclaredExtendedDataSizeMismatch};
    }
    output.extendedDataSizeValidated = true;
    return {};
}

CnmtExtendedHeaderResult validateSystemUpdateData(
    const uint8_t* data, size_t dataSize,
    CnmtExtendedMetadataSummary& output) {
    if (dataSize < CnmtExtendedHeaderReader::kSystemUpdateDataHeaderSize)
        return {CnmtExtendedHeaderError::LayoutOutOfBounds};

    const uint32_t version = read32(data);
    const uint32_t variationCount = read32(data + 4);
    if (variationCount > CnmtExtendedHeaderReader::kMaximumFirmwareVariationCount)
        return {CnmtExtendedHeaderError::SystemUpdateCountOutOfRange};

    size_t idBytes = 0;
    size_t infoBytes = 0;
    size_t idsStart = CnmtExtendedHeaderReader::kSystemUpdateDataHeaderSize;
    size_t infosStart = 0;
    size_t baseSize = 0;
    if (!checkedMultiply(variationCount,
                         CnmtExtendedHeaderReader::kFirmwareVariationIdSize,
                         idBytes) ||
        !checkedAdd(idsStart, idBytes, infosStart) ||
        !checkedMultiply(variationCount,
                         CnmtExtendedHeaderReader::kFirmwareVariationInfoSize,
                         infoBytes) ||
        !checkedAdd(infosStart, infoBytes, baseSize) ||
        baseSize > dataSize) {
        return {CnmtExtendedHeaderError::LayoutOutOfBounds};
    }

    output.systemUpdateDataVersion = version;
    output.firmwareVariationCount = variationCount;

    if (version == 1) {
        if (baseSize != dataSize)
            return {CnmtExtendedHeaderError::LayoutOutOfBounds};
        output.nestedExtendedDataValidated = true;
        output.firmwareVariationMetaCount = 0;
        return {};
    }

    if (version != 2)
        return {CnmtExtendedHeaderError::UnsupportedSystemUpdateVersion};

    uint64_t totalMetaCount = 0;
    for (uint32_t i = 0; i < variationCount; ++i) {
        const size_t infoOffset = infosStart +
            static_cast<size_t>(i) *
                CnmtExtendedHeaderReader::kFirmwareVariationInfoSize;
        const uint8_t* const info = data + infoOffset;
        const uint8_t referToBase = info[0];
        if (referToBase > 1u)
            return {CnmtExtendedHeaderError::InvalidFirmwareVariationFlag};

        const uint32_t metaCount = read32(info + 4);
        if (metaCount > CnmtExtendedHeaderReader::kMaximumVariationMetaCount)
            return {CnmtExtendedHeaderError::SystemUpdateCountOutOfRange};
        if (referToBase == 0u) {
            totalMetaCount += metaCount;
            if (totalMetaCount >
                CnmtExtendedHeaderReader::kMaximumVariationMetaCount) {
                return {CnmtExtendedHeaderError::SystemUpdateCountOutOfRange};
            }
        }
    }

    size_t metaBytes = 0;
    size_t expectedSize = 0;
    if (!checkedMultiply(static_cast<size_t>(totalMetaCount),
                         CnmtExtendedHeaderReader::kContentMetaInfoSize,
                         metaBytes) ||
        !checkedAdd(baseSize, metaBytes, expectedSize) ||
        expectedSize != dataSize) {
        return {CnmtExtendedHeaderError::LayoutOutOfBounds};
    }

    output.firmwareVariationMetaCount =
        static_cast<uint32_t>(totalMetaCount);
    output.nestedExtendedDataValidated = true;
    return {};
}

} // namespace

CnmtExtendedHeaderResult CnmtExtendedHeaderReader::parse(
    const uint8_t* bytes, size_t size,
    const CnmtSummary& parsedCnmt,
    CnmtExtendedMetadataSummary& output) {
    output = {};
    if (bytes == nullptr)
        return {CnmtExtendedHeaderError::InvalidInput};
    if (size > CnmtReader::kMaximumFileSize ||
        size < kPackagedHeaderSize + kDigestSize) {
        return {CnmtExtendedHeaderError::InvalidInput};
    }

    const uint16_t extendedHeaderSize = read16(bytes + 0x0E);
    const uint16_t contentCount = read16(bytes + 0x10);
    const uint16_t contentMetaCount = read16(bytes + 0x12);
    if (extendedHeaderSize != parsedCnmt.extendedHeaderSize ||
        contentCount != parsedCnmt.contentCount ||
        contentMetaCount != parsedCnmt.contentMetaCount ||
        bytes[0x0C] != parsedCnmt.contentMetaType) {
        return {CnmtExtendedHeaderError::CnmtLayoutMismatch};
    }

    size_t dataOffset = 0;
    if (!calculateRecordsEnd(parsedCnmt, dataOffset) ||
        dataOffset > size - kDigestSize) {
        return {CnmtExtendedHeaderError::LayoutOutOfBounds};
    }
    const size_t dataSize = size - kDigestSize - dataOffset;
    if (dataSize != parsedCnmt.opaqueExtendedDataBytes)
        return {CnmtExtendedHeaderError::CnmtLayoutMismatch};

    output.contentMetaType = parsedCnmt.contentMetaType;
    const uint8_t* const extendedHeader = bytes + kPackagedHeaderSize;
    const uint8_t* const extendedData = bytes + dataOffset;

    switch (parsedCnmt.contentMetaType) {
    case kApplication:
        output.recognizedType = true;
        if (extendedHeaderSize != kApplicationHeaderSize)
            return {CnmtExtendedHeaderError::ExtendedHeaderSizeMismatch};
        if (dataSize != 0)
            return {CnmtExtendedHeaderError::UnexpectedExtendedData};
        output.patchId = read64(extendedHeader);
        output.requiredSystemVersion = read32(extendedHeader + 8);
        output.requiredApplicationVersion = read32(extendedHeader + 0x0C);
        output.extendedHeaderValidated = true;
        output.extendedDataSizeValidated = true;
        output.nestedExtendedDataValidated = true;
        return {};

    case kPatch: {
        output.recognizedType = true;
        if (extendedHeaderSize != kPatchHeaderSize)
            return {CnmtExtendedHeaderError::ExtendedHeaderSizeMismatch};
        output.applicationId = read64(extendedHeader);
        output.requiredSystemVersion = read32(extendedHeader + 8);
        output.extendedHeaderValidated = true;
        {
            const auto declared = validateDeclaredDataSize(
                read32(extendedHeader + 0x0C), dataSize, output);
            if (!declared.ok()) return declared;
        }
        if (dataSize == 0) {
            output.nestedExtendedDataValidated = true;
            return {};
        }
        CnmtPatchExtendedDataSummary patchSummary{};
        const auto patchResult = CnmtPatchExtendedDataReader::validate(
            extendedData, dataSize, patchSummary);
        if (!patchResult.ok()) {
            return {patchResult.error ==
                        CnmtPatchExtendedDataError::AggregateCountMismatch
                    ? CnmtExtendedHeaderError::PatchExtendedDataCountMismatch
                    : CnmtExtendedHeaderError::PatchExtendedDataLayoutOutOfBounds};
        }
        output.patchHistoryCount = patchSummary.historyCount;
        output.patchDeltaHistoryCount = patchSummary.deltaHistoryCount;
        output.patchDeltaCount = patchSummary.deltaCount;
        output.patchFragmentSetCount = patchSummary.fragmentSetCount;
        output.patchHistoryContentCount = patchSummary.historyContentCount;
        output.patchDeltaContentCount = patchSummary.deltaContentCount;
        output.patchFragmentIndicatorCount = patchSummary.fragmentIndicatorCount;
        output.extendedDataOpaque = false;
        output.nestedExtendedDataValidated = true;
        return {};
    }

    case kAddOnContent:
        output.recognizedType = true;
        if (extendedHeaderSize != kAddOnContentHeaderSize)
            return {CnmtExtendedHeaderError::ExtendedHeaderSizeMismatch};
        if (dataSize != 0)
            return {CnmtExtendedHeaderError::UnexpectedExtendedData};
        output.applicationId = read64(extendedHeader);
        output.requiredApplicationVersion = read32(extendedHeader + 8);
        output.contentAccessibilities = extendedHeader[0x0C];
        output.dataPatchId = read64(extendedHeader + 0x10);
        output.extendedHeaderValidated = true;
        output.extendedDataSizeValidated = true;
        output.nestedExtendedDataValidated = true;
        return {};

    case kDelta:
        output.recognizedType = true;
        if (extendedHeaderSize != kDeltaHeaderSize)
            return {CnmtExtendedHeaderError::ExtendedHeaderSizeMismatch};
        output.applicationId = read64(extendedHeader);
        output.extendedHeaderValidated = true;
        {
            const auto declared = validateDeclaredDataSize(
                read32(extendedHeader + 8), dataSize, output);
            if (!declared.ok()) return declared;
        }
        output.extendedDataOpaque = dataSize != 0;
        output.nestedExtendedDataValidated = dataSize == 0;
        return {};

    case kSystemUpdate:
        output.recognizedType = true;
        if (extendedHeaderSize == 0) {
            output.extendedHeaderValidated = true;
            if (dataSize != 0)
                return {CnmtExtendedHeaderError::UnexpectedExtendedData};
            output.extendedDataSizeValidated = true;
            output.nestedExtendedDataValidated = true;
            return {};
        }
        if (extendedHeaderSize != kSystemUpdateHeaderSize)
            return {CnmtExtendedHeaderError::ExtendedHeaderSizeMismatch};
        output.extendedHeaderValidated = true;
        {
            const auto declared = validateDeclaredDataSize(
                read32(extendedHeader), dataSize, output);
            if (!declared.ok()) return declared;
        }
        if (dataSize == 0) {
            output.nestedExtendedDataValidated = true;
            return {};
        }
        return validateSystemUpdateData(extendedData, dataSize, output);

    default:
        // Unknown and unimplemented meta types remain structurally parsed by
        // CnmtReader but are not assigned a guessed fixed-header schema here.
        output.recognizedType = false;
        output.extendedDataOpaque = dataSize != 0;
        return {};
    }
}

} // namespace peanuts::content
