#include "switch_cnmt_patch_extended_data.h"
#include "peanuts_cnmt_ffi.h"

namespace peanuts::content {
namespace {

CnmtPatchExtendedDataError translatePatchDataError(std::int32_t status) {
    switch (status) {
        case 0: return CnmtPatchExtendedDataError::None;
        case 1: return CnmtPatchExtendedDataError::InvalidInput;
        case 2: return CnmtPatchExtendedDataError::LayoutOutOfBounds;
        case 3: return CnmtPatchExtendedDataError::AggregateCountMismatch;
        default: return CnmtPatchExtendedDataError::InvalidInput;
    }
}

} // namespace

CnmtPatchExtendedDataResult CnmtPatchExtendedDataReader::validate(
    const uint8_t* bytes, size_t size,
    CnmtPatchExtendedDataSummary& output) {
    output = {};

    PeanutsCnmtPatchExtendedDataSummaryFfi parsed{};
    const std::int32_t status =
        peanuts_cnmt_patch_extended_data_validate(bytes, size, &parsed);
    const auto error = translatePatchDataError(status);
    if (error != CnmtPatchExtendedDataError::None)
        return {error};

    output.historyCount = parsed.history_count;
    output.deltaHistoryCount = parsed.delta_history_count;
    output.deltaCount = parsed.delta_count;
    output.fragmentSetCount = parsed.fragment_set_count;
    output.historyContentCount = parsed.history_content_count;
    output.deltaContentCount = parsed.delta_content_count;
    output.fragmentIndicatorCount = parsed.fragment_indicator_count;
    return {};
}

} // namespace peanuts::content
