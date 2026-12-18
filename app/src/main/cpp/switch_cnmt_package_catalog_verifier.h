#pragma once

#include "switch_cnmt_reader.h"
#include "switch_package_nca_source.h"

#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::content {

enum class CnmtPackageCatalogError : uint8_t {
    None,
    InvalidInput,
    InvalidRecordSize,
    DuplicateContentRecord,
    ContentNotFound,
    DuplicatePackageEntry,
    ContentSizeMismatch,
    AllocationFailure,
};

struct CnmtPackageCatalogSummary {
    size_t contentRecordCount = 0;
    size_t matchedContentRecordCount = 0;
};

struct CnmtPackageCatalogResult {
    CnmtPackageCatalogError error = CnmtPackageCatalogError::None;
    size_t failingRecordIndex = static_cast<size_t>(-1);

    bool ok() const { return error == CnmtPackageCatalogError::None; }
};

// Reconciles CNMT PackagedContentInfo IDs and sizes against a previously
// enumerated NSP/PFS0 or XCI secure-HFS0 NCA catalog. This is a metadata gate:
// it does not read or hash NCA payloads.
class CnmtPackageCatalogVerifier {
public:
    static std::string makeNcaEntryName(
        const std::array<uint8_t, 16>& contentId);

    static CnmtPackageCatalogResult verify(
        const std::vector<SwitchPackageNcaEntryInfo>& packageEntries,
        const std::vector<CnmtContentRecord>& contentRecords,
        CnmtPackageCatalogSummary& output);
};

} // namespace peanuts::content
