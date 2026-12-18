#include "switch_cnmt_package_catalog_verifier.h"

#include <new>
#include <unordered_map>
#include <unordered_set>
#include <utility>

namespace peanuts::content {
namespace {

constexpr char kHexDigits[] = "0123456789abcdef";
constexpr char kNcaSuffix[] = ".nca";

} // namespace

std::string CnmtPackageCatalogVerifier::makeNcaEntryName(
    const std::array<uint8_t, 16>& contentId) {
    std::string name;
    name.reserve(36);
    for (const uint8_t value : contentId) {
        name.push_back(kHexDigits[value >> 4u]);
        name.push_back(kHexDigits[value & 0x0Fu]);
    }
    name += kNcaSuffix;
    return name;
}

CnmtPackageCatalogResult CnmtPackageCatalogVerifier::verify(
    const std::vector<SwitchPackageNcaEntryInfo>& packageEntries,
    const std::vector<CnmtContentRecord>& contentRecords,
    CnmtPackageCatalogSummary& output) {
    output = {};
    output.contentRecordCount = contentRecords.size();

    try {
        std::unordered_map<std::string, const SwitchPackageNcaEntryInfo*> entryByName;
        std::unordered_set<std::string> duplicateEntryNames;
        std::unordered_set<std::string> seenContentNames;
        entryByName.reserve(packageEntries.size());
        duplicateEntryNames.reserve(packageEntries.size());
        seenContentNames.reserve(contentRecords.size());

        for (const auto& entry : packageEntries) {
            if (entry.size == 0 || entry.name.size() < sizeof(kNcaSuffix) - 1u ||
                entry.name.compare(entry.name.size() - (sizeof(kNcaSuffix) - 1u),
                                   sizeof(kNcaSuffix) - 1u, kNcaSuffix) != 0) {
                continue;
            }

            const auto inserted = entryByName.emplace(entry.name, &entry);
            if (!inserted.second)
                duplicateEntryNames.emplace(entry.name);
        }

        for (size_t i = 0; i < contentRecords.size(); ++i) {
            const auto& record = contentRecords[i];
            if (record.size == 0 || record.size > 0xFFFFFFFFFFull) {
                return {CnmtPackageCatalogError::InvalidRecordSize, i};
            }

            const std::string expectedName = makeNcaEntryName(record.contentId);
            if (!seenContentNames.emplace(expectedName).second) {
                return {CnmtPackageCatalogError::DuplicateContentRecord, i};
            }

            if (duplicateEntryNames.find(expectedName) != duplicateEntryNames.end()) {
                return {CnmtPackageCatalogError::DuplicatePackageEntry, i};
            }

            const auto found = entryByName.find(expectedName);
            if (found == entryByName.end())
                return {CnmtPackageCatalogError::ContentNotFound, i};

            if (found->second->size != record.size)
                return {CnmtPackageCatalogError::ContentSizeMismatch, i};

            ++output.matchedContentRecordCount;
        }

        return {};
    } catch (const std::bad_alloc&) {
        output = {};
        return {CnmtPackageCatalogError::AllocationFailure,
                static_cast<size_t>(-1)};
    }
}

} // namespace peanuts::content
