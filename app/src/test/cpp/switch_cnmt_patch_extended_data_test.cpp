#include "switch_cnmt_patch_extended_data.h"

#include <cassert>
#include <cstdint>
#include <vector>

using namespace peanuts::content;

namespace {

void put16(std::vector<uint8_t>& bytes, size_t offset, uint16_t value) {
    bytes[offset] = static_cast<uint8_t>(value);
    bytes[offset + 1] = static_cast<uint8_t>(value >> 8u);
}

void put32(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    for (size_t i = 0; i < 4; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}

std::vector<uint8_t> makeEmptyPatchData() {
    return std::vector<uint8_t>(CnmtPatchExtendedDataReader::kPatchHeaderSize, 0);
}

std::vector<uint8_t> makePatchDataWithAllTables() {
    const size_t historyOffset = CnmtPatchExtendedDataReader::kPatchHeaderSize;
    const size_t deltaHistoryOffset =
        historyOffset + CnmtPatchExtendedDataReader::kPatchHistoryHeaderSize;
    const size_t deltaOffset =
        deltaHistoryOffset + CnmtPatchExtendedDataReader::kPatchDeltaHistorySize;
    const size_t fragmentSetOffset =
        deltaOffset + CnmtPatchExtendedDataReader::kPatchDeltaHeaderSize;
    const size_t historyContentOffset =
        fragmentSetOffset + CnmtPatchExtendedDataReader::kFragmentSetSize;
    const size_t deltaContentOffset =
        historyContentOffset + CnmtPatchExtendedDataReader::kContentInfoSize;
    const size_t indicatorsOffset =
        deltaContentOffset + CnmtPatchExtendedDataReader::kPackagedContentInfoSize;
    std::vector<uint8_t> data(
        indicatorsOffset + 2 * CnmtPatchExtendedDataReader::kFragmentIndicatorSize, 0);

    put32(data, 0x00, 1); // history_count
    put32(data, 0x04, 1); // delta_history_count
    put32(data, 0x08, 1); // delta_count
    put32(data, 0x0C, 1); // fragment_set_count
    put32(data, 0x10, 1); // history_content_total_count
    put32(data, 0x14, 1); // delta_content_total_count

    put16(data, historyOffset + 0x30, 1); // PatchHistoryHeader::content_count
    put16(data, deltaOffset + 0x18, 1); // DeltaMetaExtendedDataHeader::fragment_set_count
    put16(data, deltaOffset + 0x20, 1); // PatchDeltaHeader::content_count
    put16(data, fragmentSetOffset + 0x2C, 2); // FragmentSet::fragment_count
    (void)indicatorsOffset;
    return data;
}

void testAcceptsEmptyPatchTables() {
    const auto data = makeEmptyPatchData();
    CnmtPatchExtendedDataSummary summary{};
    const auto result = CnmtPatchExtendedDataReader::validate(
        data.data(), data.size(), summary);
    assert(result.ok());
    assert(summary.historyCount == 0);
    assert(summary.deltaHistoryCount == 0);
    assert(summary.deltaCount == 0);
    assert(summary.fragmentSetCount == 0);
    assert(summary.historyContentCount == 0);
    assert(summary.deltaContentCount == 0);
    assert(summary.fragmentIndicatorCount == 0);
}

void testValidatesEveryPatchTableAndAggregateCount() {
    const auto data = makePatchDataWithAllTables();
    CnmtPatchExtendedDataSummary summary{};
    const auto result = CnmtPatchExtendedDataReader::validate(
        data.data(), data.size(), summary);
    assert(result.ok());
    assert(summary.historyCount == 1);
    assert(summary.deltaHistoryCount == 1);
    assert(summary.deltaCount == 1);
    assert(summary.fragmentSetCount == 1);
    assert(summary.historyContentCount == 1);
    assert(summary.deltaContentCount == 1);
    assert(summary.fragmentIndicatorCount == 2);
}

void testRejectsAggregateCountMismatch() {
    auto data = makePatchDataWithAllTables();
    put16(data, CnmtPatchExtendedDataReader::kPatchHeaderSize + 0x30, 2); // Per-history total disagrees.
    CnmtPatchExtendedDataSummary summary{};
    const auto result = CnmtPatchExtendedDataReader::validate(
        data.data(), data.size(), summary);
    assert(result.error == CnmtPatchExtendedDataError::AggregateCountMismatch);

    data = makePatchDataWithAllTables();
    put16(data, CnmtPatchExtendedDataReader::kPatchHeaderSize +
        CnmtPatchExtendedDataReader::kPatchHistoryHeaderSize +
        CnmtPatchExtendedDataReader::kPatchDeltaHistorySize + 0x18, 0); // Per-delta total disagrees.
    assert(CnmtPatchExtendedDataReader::validate(
        data.data(), data.size(), summary).error ==
        CnmtPatchExtendedDataError::AggregateCountMismatch);

    data = makePatchDataWithAllTables();
    const size_t deltaOffset = CnmtPatchExtendedDataReader::kPatchHeaderSize +
        CnmtPatchExtendedDataReader::kPatchHistoryHeaderSize +
        CnmtPatchExtendedDataReader::kPatchDeltaHistorySize;
    put16(data, deltaOffset + 0x20, 0); // Delta's packaged-content total disagrees.
    assert(CnmtPatchExtendedDataReader::validate(
        data.data(), data.size(), summary).error ==
        CnmtPatchExtendedDataError::AggregateCountMismatch);
}

void testRejectsTruncatedTablesAndFragmentIndicators() {
    auto data = makePatchDataWithAllTables();
    data.pop_back();
    CnmtPatchExtendedDataSummary summary{};
    assert(CnmtPatchExtendedDataReader::validate(
        data.data(), data.size(), summary).error ==
        CnmtPatchExtendedDataError::LayoutOutOfBounds);

    data = makePatchDataWithAllTables();
    const size_t fragmentSetOffset =
        CnmtPatchExtendedDataReader::kPatchHeaderSize +
        CnmtPatchExtendedDataReader::kPatchHistoryHeaderSize +
        CnmtPatchExtendedDataReader::kPatchDeltaHistorySize +
        CnmtPatchExtendedDataReader::kPatchDeltaHeaderSize;
    put16(data, fragmentSetOffset + 0x2C, 3); // Requires one more indicator.
    assert(CnmtPatchExtendedDataReader::validate(
        data.data(), data.size(), summary).error ==
        CnmtPatchExtendedDataError::LayoutOutOfBounds);
}

void testRejectsUnaccountedTrailingBytesAndClearsOutput() {
    auto data = makeEmptyPatchData();
    data.push_back(0);
    CnmtPatchExtendedDataSummary summary{};
    summary.historyCount = 99;
    const auto result = CnmtPatchExtendedDataReader::validate(
        data.data(), data.size(), summary);
    assert(result.error == CnmtPatchExtendedDataError::LayoutOutOfBounds);
    assert(summary.historyCount == 0);
    assert(summary.deltaHistoryCount == 0);
    assert(summary.deltaCount == 0);
    assert(summary.fragmentSetCount == 0);
    assert(summary.historyContentCount == 0);
    assert(summary.deltaContentCount == 0);
    assert(summary.fragmentIndicatorCount == 0);
}

void testRejectsMissingHeaderAndNullInput() {
    CnmtPatchExtendedDataSummary summary{};
    const uint8_t byte = 0;
    assert(CnmtPatchExtendedDataReader::validate(
        nullptr, CnmtPatchExtendedDataReader::kPatchHeaderSize, summary).error ==
        CnmtPatchExtendedDataError::InvalidInput);
    assert(CnmtPatchExtendedDataReader::validate(
        &byte, 1, summary).error ==
        CnmtPatchExtendedDataError::InvalidInput);
    assert(CnmtPatchExtendedDataReader::validate(
        &byte, CnmtReader::kMaximumFileSize + 1, summary).error ==
        CnmtPatchExtendedDataError::InvalidInput);
}

} // namespace

int main() {
    testAcceptsEmptyPatchTables();
    testValidatesEveryPatchTableAndAggregateCount();
    testRejectsAggregateCountMismatch();
    testRejectsTruncatedTablesAndFragmentIndicators();
    testRejectsMissingHeaderAndNullInput();
    testRejectsUnaccountedTrailingBytesAndClearsOutput();
    return 0;
}
