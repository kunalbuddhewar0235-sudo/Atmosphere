#include "switch_cnmt_package_catalog_verifier.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <string>
#include <vector>

using namespace peanuts::content;

namespace {

CnmtContentRecord makeRecord(uint8_t seed, uint64_t size) {
    CnmtContentRecord record{};
    for (size_t i = 0; i < record.contentId.size(); ++i)
        record.contentId[i] = static_cast<uint8_t>(seed + i);
    record.size = size;
    return record;
}

SwitchPackageNcaEntryInfo makeEntry(const CnmtContentRecord& record) {
    SwitchPackageNcaEntryInfo entry{};
    entry.name = CnmtPackageCatalogVerifier::makeNcaEntryName(record.contentId);
    entry.size = record.size;
    return entry;
}

void testCreatesAtmosphereNcaNames() {
    std::array<uint8_t, 16> contentId{};
    for (size_t i = 0; i < contentId.size(); ++i)
        contentId[i] = static_cast<uint8_t>(i);
    assert(CnmtPackageCatalogVerifier::makeNcaEntryName(contentId) ==
           "000102030405060708090a0b0c0d0e0f.nca");
}

void testMatchesContentIdsAndSizes() {
    const auto first = makeRecord(0x10, 0x1200);
    const auto second = makeRecord(0x40, 0x3400);
    auto unrelated = makeRecord(0x70, 0x5600);

    std::vector<SwitchPackageNcaEntryInfo> entries{
        makeEntry(first), makeEntry(second), makeEntry(unrelated)};
    SwitchPackageNcaEntryInfo metaEntry{};
    metaEntry.name = "0123456789abcdef0123456789abcdef.cnmt.nca";
    metaEntry.size = 0x10000;
    metaEntry.isContentMetaNca = true;
    entries.push_back(metaEntry);

    CnmtPackageCatalogSummary summary{};
    const std::vector<CnmtContentRecord> records{first, second};
    const auto result = CnmtPackageCatalogVerifier::verify(
        entries, records, summary);
    assert(result.ok());
    assert(summary.contentRecordCount == 2);
    assert(summary.matchedContentRecordCount == 2);
}

void testRejectsMissingContentEntry() {
    const auto record = makeRecord(0x21, 0x2000);
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {}, {record}, summary);
    assert(result.error == CnmtPackageCatalogError::ContentNotFound);
    assert(result.failingRecordIndex == 0);
    assert(summary.contentRecordCount == 1);
    assert(summary.matchedContentRecordCount == 0);
}

void testRejectsContentSizeMismatch() {
    const auto record = makeRecord(0x22, 0x2000);
    auto entry = makeEntry(record);
    entry.size += 1;
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {entry}, {record}, summary);
    assert(result.error == CnmtPackageCatalogError::ContentSizeMismatch);
    assert(result.failingRecordIndex == 0);
}

void testRejectsDuplicatePackageNames() {
    const auto record = makeRecord(0x23, 0x3000);
    const auto entry = makeEntry(record);
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {entry, entry}, {record}, summary);
    assert(result.error == CnmtPackageCatalogError::DuplicatePackageEntry);
    assert(result.failingRecordIndex == 0);
}

void testRejectsDuplicateCnmtContentIds() {
    const auto record = makeRecord(0x24, 0x4000);
    const auto entry = makeEntry(record);
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {entry}, {record, record}, summary);
    assert(result.error == CnmtPackageCatalogError::DuplicateContentRecord);
    assert(result.failingRecordIndex == 1);
    assert(summary.matchedContentRecordCount == 1);
}

void testRejectsZeroSizedContentRecords() {
    const auto record = makeRecord(0x25, 0);
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {makeEntry(record)}, {record}, summary);
    assert(result.error == CnmtPackageCatalogError::InvalidRecordSize);
}

void testAcceptsEmptyCnmtContentList() {
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {}, {}, summary);
    assert(result.ok());
    assert(summary.contentRecordCount == 0);
    assert(summary.matchedContentRecordCount == 0);
}

void testAcceptsMaximumU40ContentSize() {
    constexpr uint64_t maximumU40 = 0xFFFFFFFFFFull;
    const auto record = makeRecord(0x61, maximumU40);
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {makeEntry(record)}, {record}, summary);
    assert(result.ok());
    assert(summary.contentRecordCount == 1);
    assert(summary.matchedContentRecordCount == 1);
}

void testRejectsContentSizeOutsideU40Range() {
    const auto record = makeRecord(0x62, 0x10000000000ull);
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {makeEntry(record)}, {record}, summary);
    assert(result.error == CnmtPackageCatalogError::InvalidRecordSize);
    assert(result.failingRecordIndex == 0);
}

void testPreservesPartialMatchesWhenLaterRecordFails() {
    const auto first = makeRecord(0x63, 0x3000);
    const auto second = makeRecord(0x83, 0x5000);
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {makeEntry(first)}, {first, second}, summary);
    assert(result.error == CnmtPackageCatalogError::ContentNotFound);
    assert(result.failingRecordIndex == 1);
    assert(summary.contentRecordCount == 2);
    assert(summary.matchedContentRecordCount == 1);
}

void testRejectsUppercaseContentIdFilename() {
    const auto record = makeRecord(0x64, 0x4000);
    auto entry = makeEntry(record);
    for (size_t i = 0; i < 32; ++i) {
        char& value = entry.name[i];
        if (value >= 'a' && value <= 'f')
            value = static_cast<char>(value - 'a' + 'A');
    }
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {entry}, {record}, summary);
    assert(result.error == CnmtPackageCatalogError::ContentNotFound);
}

void testIgnoresZeroSizedPackageEntry() {
    const auto record = makeRecord(0x65, 0x5000);
    auto entry = makeEntry(record);
    entry.size = 0;
    CnmtPackageCatalogSummary summary{};
    const auto result = CnmtPackageCatalogVerifier::verify(
        {entry}, {record}, summary);
    assert(result.error == CnmtPackageCatalogError::ContentNotFound);
}

} // namespace

int main() {
    testCreatesAtmosphereNcaNames();
    testMatchesContentIdsAndSizes();
    testRejectsMissingContentEntry();
    testRejectsContentSizeMismatch();
    testRejectsDuplicatePackageNames();
    testRejectsDuplicateCnmtContentIds();
    testRejectsZeroSizedContentRecords();
    testAcceptsEmptyCnmtContentList();
    testAcceptsMaximumU40ContentSize();
    testRejectsContentSizeOutsideU40Range();
    testPreservesPartialMatchesWhenLaterRecordFails();
    testRejectsUppercaseContentIdFilename();
    testIgnoresZeroSizedPackageEntry();
    return 0;
}
