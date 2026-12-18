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

bool appendTable(
    size_t currentOffset, uint32_t count, size_t itemSize,
    size_t totalSize, size_t& nextOffset) {
    size_t tableBytes = 0;
    return checkedMultiply(static_cast<size_t>(count), itemSize, tableBytes) &&
           checkedAdd(currentOffset, tableBytes, nextOffset) &&
           nextOffset <= totalSize;
}

} // namespace

CnmtPatchExtendedDataResult CnmtPatchExtendedDataReader::validate(
    const uint8_t* bytes, size_t size,
    CnmtPatchExtendedDataSummary& output) {
    output = {};
    if (bytes == nullptr || size < kPatchHeaderSize ||
        size > CnmtReader::kMaximumFileSize) {
        return {CnmtPatchExtendedDataError::InvalidInput};
    }

    const uint32_t historyCount = read32(bytes + 0x00);
    const uint32_t deltaHistoryCount = read32(bytes + 0x04);
    const uint32_t deltaCount = read32(bytes + 0x08);
    const uint32_t fragmentSetCount = read32(bytes + 0x0C);
    const uint32_t historyContentCount = read32(bytes + 0x10);
    const uint32_t deltaContentCount = read32(bytes + 0x14);

    size_t historyOffset = kPatchHeaderSize;
    size_t deltaHistoryOffset = 0;
    size_t deltaOffset = 0;
    size_t fragmentSetOffset = 0;
    size_t historyContentOffset = 0;
    size_t deltaContentOffset = 0;
    size_t tablesEnd = 0;

    if (!appendTable(historyOffset, historyCount, kPatchHistoryHeaderSize,
                     size, deltaHistoryOffset) ||
        !appendTable(deltaHistoryOffset, deltaHistoryCount,
                     kPatchDeltaHistorySize, size, deltaOffset) ||
        !appendTable(deltaOffset, deltaCount, kPatchDeltaHeaderSize,
                     size, fragmentSetOffset) ||
        !appendTable(fragmentSetOffset, fragmentSetCount, kFragmentSetSize,
                     size, historyContentOffset) ||
        !appendTable(historyContentOffset, historyContentCount,
                     kContentInfoSize, size, deltaContentOffset) ||
        !appendTable(deltaContentOffset, deltaContentCount,
                     kPackagedContentInfoSize, size, tablesEnd)) {
        return {CnmtPatchExtendedDataError::LayoutOutOfBounds};
    }

    uint64_t historyContentSum = 0;
    for (uint32_t i = 0; i < historyCount; ++i) {
        const size_t recordOffset = historyOffset +
            static_cast<size_t>(i) * kPatchHistoryHeaderSize;
        historyContentSum += read16(bytes + recordOffset + 0x30);
        if (historyContentSum > UINT32_MAX)
            return {CnmtPatchExtendedDataError::AggregateCountMismatch};
    }

    uint64_t deltaContentSum = 0;
    uint64_t deltaFragmentSetSum = 0;
    for (uint32_t i = 0; i < deltaCount; ++i) {
        const size_t recordOffset = deltaOffset +
            static_cast<size_t>(i) * kPatchDeltaHeaderSize;
        deltaFragmentSetSum += read16(bytes + recordOffset + 0x18);
        deltaContentSum += read16(bytes + recordOffset + 0x20);
        if (deltaFragmentSetSum > UINT32_MAX ||
            deltaContentSum > UINT32_MAX) {
            return {CnmtPatchExtendedDataError::AggregateCountMismatch};
        }
    }

    if (historyContentSum != historyContentCount ||
        deltaContentSum != deltaContentCount ||
        deltaFragmentSetSum != fragmentSetCount) {
        return {CnmtPatchExtendedDataError::AggregateCountMismatch};
    }

    uint64_t fragmentIndicatorCount = 0;
    for (uint32_t i = 0; i < fragmentSetCount; ++i) {
        const size_t recordOffset = fragmentSetOffset +
            static_cast<size_t>(i) * kFragmentSetSize;
        fragmentIndicatorCount += read16(bytes + recordOffset + 0x2C);
        if (fragmentIndicatorCount > UINT32_MAX)
            return {CnmtPatchExtendedDataError::AggregateCountMismatch};
    }

    size_t indicatorBytes = 0;
    size_t expectedSize = 0;
    if (!checkedMultiply(static_cast<size_t>(fragmentIndicatorCount),
                         kFragmentIndicatorSize, indicatorBytes) ||
        !checkedAdd(tablesEnd, indicatorBytes, expectedSize) ||
        expectedSize != size) {
        return {CnmtPatchExtendedDataError::LayoutOutOfBounds};
    }

    output.historyCount = historyCount;
    output.deltaHistoryCount = deltaHistoryCount;
    output.deltaCount = deltaCount;
    output.fragmentSetCount = fragmentSetCount;
    output.historyContentCount = historyContentCount;
    output.deltaContentCount = deltaContentCount;
    output.fragmentIndicatorCount =
        static_cast<uint32_t>(fragmentIndicatorCount);
    return {};
}

} // namespace peanuts::content
