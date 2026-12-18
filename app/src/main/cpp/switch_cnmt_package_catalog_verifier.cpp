#include "switch_cnmt_package_catalog_verifier.h"
#include "peanuts_cnmt_ffi.h"

#include <algorithm>
#include <new>
#include <vector>

namespace peanuts::content {
namespace {

CnmtPackageCatalogError translateCatalogError(std::int32_t error) {
    switch (error) {
        case 0: return CnmtPackageCatalogError::None;
        case 1: return CnmtPackageCatalogError::InvalidInput;
        case 2: return CnmtPackageCatalogError::InvalidRecordSize;
        case 3: return CnmtPackageCatalogError::DuplicateContentRecord;
        case 4: return CnmtPackageCatalogError::ContentNotFound;
        case 5: return CnmtPackageCatalogError::DuplicatePackageEntry;
        case 6: return CnmtPackageCatalogError::ContentSizeMismatch;
        case 7: return CnmtPackageCatalogError::AllocationFailure;
        default: return CnmtPackageCatalogError::InvalidInput;
    }
}

} // namespace

std::string CnmtPackageCatalogVerifier::makeNcaEntryName(
    const std::array<uint8_t, 16>& contentId) {
    std::array<uint8_t, 36> name{};
    if (peanuts_cnmt_make_nca_entry_name(contentId.data(), name.data()) != 0)
        return {};
    return std::string(reinterpret_cast<const char*>(name.data()), name.size());
}

CnmtPackageCatalogResult CnmtPackageCatalogVerifier::verify(
    const std::vector<SwitchPackageNcaEntryInfo>& packageEntries,
    const std::vector<CnmtContentRecord>& contentRecords,
    CnmtPackageCatalogSummary& output) {
    output = {};
    output.contentRecordCount = contentRecords.size();

    // Reject pathological external callers before the adapter allocates its
    // borrowed-descriptor and fixed-layout record arrays.
    if (packageEntries.size() > 65'536 || contentRecords.size() > 4'096) {
        return {CnmtPackageCatalogError::InvalidInput,
                static_cast<size_t>(-1)};
    }

    try {
        std::vector<PeanutsCnmtPackageEntryFfi> entries;
        entries.reserve(packageEntries.size());
        for (const auto& entry : packageEntries) {
            entries.push_back({
                reinterpret_cast<const std::uint8_t*>(entry.name.data()),
                entry.name.size(),
                entry.size,
            });
        }

        std::vector<PeanutsCnmtContentRecordFfi> records;
        records.reserve(contentRecords.size());
        for (const auto& record : contentRecords) {
            PeanutsCnmtContentRecordFfi ffiRecord{};
            std::copy(record.hash.begin(), record.hash.end(), ffiRecord.hash);
            std::copy(record.contentId.begin(), record.contentId.end(),
                      ffiRecord.content_id);
            ffiRecord.size = record.size;
            ffiRecord.attributes = record.attributes;
            ffiRecord.content_type = record.contentType;
            ffiRecord.id_offset = record.idOffset;
            records.push_back(ffiRecord);
        }

        PeanutsCnmtCatalogResultFfi nativeResult{};
        const std::int32_t status = peanuts_cnmt_verify_package_catalog(
            entries.empty() ? nullptr : entries.data(), entries.size(),
            records.empty() ? nullptr : records.data(), records.size(),
            &nativeResult);

        const std::int32_t error = nativeResult.error != 0
            ? nativeResult.error
            : status;
        const auto translated = translateCatalogError(error);
        if (translated == CnmtPackageCatalogError::AllocationFailure) {
            output = {};
            return {translated, static_cast<size_t>(-1)};
        }

        output.contentRecordCount = nativeResult.content_record_count;
        output.matchedContentRecordCount =
            nativeResult.matched_content_record_count;
        return {translated, nativeResult.failing_record_index};
    } catch (const std::bad_alloc&) {
        output = {};
        return {CnmtPackageCatalogError::AllocationFailure,
                static_cast<size_t>(-1)};
    }
}

} // namespace peanuts::content
