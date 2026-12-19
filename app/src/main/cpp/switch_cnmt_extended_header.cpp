#include "switch_cnmt_extended_header.h"
#include "peanuts_cnmt_ffi.h"

namespace peanuts::content {
namespace {

CnmtExtendedHeaderError translateExtendedHeaderError(std::int32_t status) {
    switch (status) {
        case 0: return CnmtExtendedHeaderError::None;
        case 1: return CnmtExtendedHeaderError::InvalidInput;
        case 2: return CnmtExtendedHeaderError::CnmtLayoutMismatch;
        case 3: return CnmtExtendedHeaderError::ExtendedHeaderSizeMismatch;
        case 4: return CnmtExtendedHeaderError::UnexpectedExtendedData;
        case 5: return CnmtExtendedHeaderError::DeclaredExtendedDataSizeMismatch;
        case 6: return CnmtExtendedHeaderError::UnsupportedSystemUpdateVersion;
        case 7: return CnmtExtendedHeaderError::SystemUpdateCountOutOfRange;
        case 8: return CnmtExtendedHeaderError::InvalidFirmwareVariationFlag;
        case 9: return CnmtExtendedHeaderError::LayoutOutOfBounds;
        case 10: return CnmtExtendedHeaderError::PatchExtendedDataLayoutOutOfBounds;
        case 11: return CnmtExtendedHeaderError::PatchExtendedDataCountMismatch;
        default: return CnmtExtendedHeaderError::InvalidInput;
    }
}

void copySummary(
    const PeanutsCnmtExtendedMetadataSummaryFfi& source,
    CnmtExtendedMetadataSummary& output) {
    output.contentMetaType = source.content_meta_type;
    output.recognizedType = source.recognized_type != 0;
    output.extendedHeaderValidated = source.extended_header_validated != 0;
    output.extendedDataSizeValidated = source.extended_data_size_validated != 0;
    output.nestedExtendedDataValidated = source.nested_extended_data_validated != 0;
    output.extendedDataOpaque = source.extended_data_opaque != 0;
    output.applicationId = source.application_id;
    output.patchId = source.patch_id;
    output.dataPatchId = source.data_patch_id;
    output.requiredSystemVersion = source.required_system_version;
    output.requiredApplicationVersion = source.required_application_version;
    output.contentAccessibilities = source.content_accessibilities;
    output.declaredExtendedDataSize = source.declared_extended_data_size;
    output.systemUpdateDataVersion = source.system_update_data_version;
    output.firmwareVariationCount = source.firmware_variation_count;
    output.firmwareVariationMetaCount = source.firmware_variation_meta_count;
    output.patchHistoryCount = source.patch_history_count;
    output.patchDeltaHistoryCount = source.patch_delta_history_count;
    output.patchDeltaCount = source.patch_delta_count;
    output.patchFragmentSetCount = source.patch_fragment_set_count;
    output.patchHistoryContentCount = source.patch_history_content_count;
    output.patchDeltaContentCount = source.patch_delta_content_count;
    output.patchFragmentIndicatorCount = source.patch_fragment_indicator_count;
}

} // namespace

CnmtExtendedHeaderResult CnmtExtendedHeaderReader::parse(
    const uint8_t* bytes, size_t size,
    const CnmtSummary& parsedCnmt,
    CnmtExtendedMetadataSummary& output) {
    output = {};

    const PeanutsCnmtExtendedHeaderInputFfi input{
        parsedCnmt.contentMetaType,
        0,
        parsedCnmt.extendedHeaderSize,
        parsedCnmt.contentCount,
        parsedCnmt.contentMetaCount,
        parsedCnmt.opaqueExtendedDataBytes,
    };
    PeanutsCnmtExtendedMetadataSummaryFfi parsed{};
    const std::int32_t status = peanuts_cnmt_extended_header_parse(
        bytes, size, &input, &parsed);

    // Preserve the old reader's partial metadata on validation errors.
    copySummary(parsed, output);
    return {translateExtendedHeaderError(status)};
}

} // namespace peanuts::content
