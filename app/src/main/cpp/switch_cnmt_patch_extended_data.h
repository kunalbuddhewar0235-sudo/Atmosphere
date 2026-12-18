#pragma once

#include "switch_cnmt_reader.h"

#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class CnmtPatchExtendedDataError : uint8_t {
    None,
    InvalidInput,
    LayoutOutOfBounds,
    AggregateCountMismatch,
};

struct CnmtPatchExtendedDataSummary {
    uint32_t historyCount = 0;
    uint32_t deltaHistoryCount = 0;
    uint32_t deltaCount = 0;
    uint32_t fragmentSetCount = 0;
    uint32_t historyContentCount = 0;
    uint32_t deltaContentCount = 0;
    uint32_t fragmentIndicatorCount = 0;
};

struct CnmtPatchExtendedDataResult {
    CnmtPatchExtendedDataError error = CnmtPatchExtendedDataError::None;
    bool ok() const { return error == CnmtPatchExtendedDataError::None; }
};

// Validates the Patch CNMT extended-data table graph without interpreting
// Patch history keys, content identities, delta fragments or install actions.
// All counts are reconciled to their aggregate header fields and the input
// span must be consumed exactly.
class CnmtPatchExtendedDataReader {
public:
    static constexpr size_t kPatchHeaderSize = 0x1C;
    static constexpr size_t kPatchHistoryHeaderSize = 0x38;
    static constexpr size_t kPatchDeltaHistorySize = 0x28;
    static constexpr size_t kPatchDeltaHeaderSize = 0x28;
    static constexpr size_t kFragmentSetSize = 0x34;
    static constexpr size_t kContentInfoSize = 0x18;
    static constexpr size_t kPackagedContentInfoSize = CnmtReader::kPackagedContentInfoSize;
    static constexpr size_t kFragmentIndicatorSize = 0x04;

    static CnmtPatchExtendedDataResult validate(
        const uint8_t* bytes, size_t size,
        CnmtPatchExtendedDataSummary& output);
};

} // namespace peanuts::content
