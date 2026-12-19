#include "switch_cnmt_extended_header.h"
#include "switch_cnmt_patch_extended_data.h"

#include <algorithm>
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

void put64(std::vector<uint8_t>& bytes, size_t offset, uint64_t value) {
    for (size_t i = 0; i < 8; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}

struct Fixture {
    std::vector<uint8_t> bytes;
    CnmtSummary summary;
};

Fixture makeFixture(
    uint8_t type, size_t extendedHeaderSize,
    const std::vector<uint8_t>& extendedData = {}) {
    const size_t total = CnmtReader::kHeaderSize + extendedHeaderSize +
                         extendedData.size() + CnmtReader::kDigestSize;
    Fixture fixture{};
    fixture.bytes.assign(total, 0);
    fixture.bytes[0x0C] = type;
    put16(fixture.bytes, 0x0E, static_cast<uint16_t>(extendedHeaderSize));
    put16(fixture.bytes, 0x10, 0);
    put16(fixture.bytes, 0x12, 0);
    if (!extendedData.empty()) {
        std::copy(extendedData.begin(), extendedData.end(),
                  fixture.bytes.begin() + CnmtReader::kHeaderSize +
                      extendedHeaderSize);
    }

    std::vector<CnmtContentRecord> contents;
    std::vector<CnmtContentMetaRecord> contentMeta;
    const auto parsed = CnmtReader::parse(
        fixture.bytes.data(), fixture.bytes.size(),
        fixture.summary, contents, contentMeta);
    assert(parsed.ok());
    return fixture;
}

CnmtExtendedHeaderResult parse(
    const Fixture& fixture, CnmtExtendedMetadataSummary& metadata) {
    return CnmtExtendedHeaderReader::parse(
        fixture.bytes.data(), fixture.bytes.size(),
        fixture.summary, metadata);
}

void testApplicationExtendedHeader() {
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kApplication,
        CnmtExtendedHeaderReader::kApplicationHeaderSize);
    put64(fixture.bytes, 0x20, 0x0100ABCD00000000ull);
    put32(fixture.bytes, 0x28, 0x12345678);
    put32(fixture.bytes, 0x2C, 0x87654321);
    CnmtExtendedMetadataSummary metadata{};
    const auto result = parse(fixture, metadata);
    assert(result.ok());
    assert(metadata.recognizedType);
    assert(metadata.extendedHeaderValidated);
    assert(metadata.extendedDataSizeValidated);
    assert(metadata.nestedExtendedDataValidated);
    assert(!metadata.extendedDataOpaque);
    assert(metadata.patchId == 0x0100ABCD00000000ull);
    assert(metadata.requiredSystemVersion == 0x12345678);
    assert(metadata.requiredApplicationVersion == 0x87654321);
}

void testPatchDeclaredExtendedDataSize() {
    std::vector<uint8_t> data(
        CnmtPatchExtendedDataReader::kPatchHeaderSize, 0);
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kPatch,
        CnmtExtendedHeaderReader::kPatchHeaderSize, data);
    put64(fixture.bytes, 0x20, 0x0100ABCD11110000ull);
    put32(fixture.bytes, 0x28, 0x23456789);
    put32(fixture.bytes, 0x2C, static_cast<uint32_t>(data.size()));
    CnmtExtendedMetadataSummary metadata{};
    auto result = parse(fixture, metadata);
    assert(result.ok());
    assert(metadata.applicationId == 0x0100ABCD11110000ull);
    assert(metadata.requiredSystemVersion == 0x23456789);
    assert(metadata.declaredExtendedDataSize == data.size());
    assert(metadata.extendedHeaderValidated && metadata.extendedDataSizeValidated);
    assert(!metadata.extendedDataOpaque && metadata.nestedExtendedDataValidated);
    assert(metadata.patchHistoryCount == 0 && metadata.patchDeltaCount == 0);

    put32(fixture.bytes, 0x2C, static_cast<uint32_t>(data.size() - 1));
    result = parse(fixture, metadata);
    assert(result.error ==
           CnmtExtendedHeaderError::DeclaredExtendedDataSizeMismatch);
}

void testAddOnContentExtendedHeader() {
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kAddOnContent,
        CnmtExtendedHeaderReader::kAddOnContentHeaderSize);
    put64(fixture.bytes, 0x20, 0x0100ABCD22220000ull);
    put32(fixture.bytes, 0x28, 0x10203040);
    fixture.bytes[0x2C] = 0x05;
    put64(fixture.bytes, 0x30, 0x0100ABCD33330000ull);
    CnmtExtendedMetadataSummary metadata{};
    const auto result = parse(fixture, metadata);
    assert(result.ok());
    assert(metadata.applicationId == 0x0100ABCD22220000ull);
    assert(metadata.requiredApplicationVersion == 0x10203040);
    assert(metadata.contentAccessibilities == 0x05);
    assert(metadata.dataPatchId == 0x0100ABCD33330000ull);
    assert(metadata.extendedHeaderValidated && metadata.nestedExtendedDataValidated);
}

void testDeltaDeclaredExtendedDataSize() {
    std::vector<uint8_t> data(3, 0x19);
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kDelta,
        CnmtExtendedHeaderReader::kDeltaHeaderSize, data);
    put64(fixture.bytes, 0x20, 0x0100ABCD44440000ull);
    put32(fixture.bytes, 0x28, static_cast<uint32_t>(data.size()));
    CnmtExtendedMetadataSummary metadata{};
    const auto result = parse(fixture, metadata);
    assert(result.ok());
    assert(metadata.applicationId == 0x0100ABCD44440000ull);
    assert(metadata.extendedDataSizeValidated && metadata.extendedDataOpaque);
}

std::vector<uint8_t> makeSystemUpdateDataV1(uint32_t count) {
    const size_t size = CnmtExtendedHeaderReader::kSystemUpdateDataHeaderSize +
        static_cast<size_t>(count) *
            (CnmtExtendedHeaderReader::kFirmwareVariationIdSize +
             CnmtExtendedHeaderReader::kFirmwareVariationInfoSize);
    std::vector<uint8_t> data(size, 0);
    put32(data, 0, 1);
    put32(data, 4, count);
    for (uint32_t i = 0; i < count; ++i) {
        put32(data, 8 + static_cast<size_t>(i) * 4, 100 + i);
    }
    return data;
}

std::vector<uint8_t> makeSystemUpdateDataV2(
    const std::vector<uint32_t>& counts,
    const std::vector<uint8_t>& referToBase) {
    assert(counts.size() == referToBase.size());
    const size_t count = counts.size();
    uint64_t metaCount = 0;
    for (size_t i = 0; i < count; ++i) {
        if (referToBase[i] == 0) metaCount += counts[i];
    }
    const size_t baseSize = CnmtExtendedHeaderReader::kSystemUpdateDataHeaderSize +
        count * CnmtExtendedHeaderReader::kFirmwareVariationIdSize +
        count * CnmtExtendedHeaderReader::kFirmwareVariationInfoSize;
    std::vector<uint8_t> data(baseSize +
        static_cast<size_t>(metaCount) *
            CnmtExtendedHeaderReader::kContentMetaInfoSize, 0);
    put32(data, 0, 2);
    put32(data, 4, static_cast<uint32_t>(count));
    const size_t idsStart = CnmtExtendedHeaderReader::kSystemUpdateDataHeaderSize;
    const size_t infosStart = idsStart +
        count * CnmtExtendedHeaderReader::kFirmwareVariationIdSize;
    for (size_t i = 0; i < count; ++i) {
        put32(data, idsStart + i * 4, static_cast<uint32_t>(200 + i));
        const size_t info = infosStart +
            i * CnmtExtendedHeaderReader::kFirmwareVariationInfoSize;
        data[info] = referToBase[i];
        put32(data, info + 4, counts[i]);
    }
    return data;
}

void testSystemUpdateVersionOneVariationTable() {
    const auto data = makeSystemUpdateDataV1(2);
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kSystemUpdate,
        CnmtExtendedHeaderReader::kSystemUpdateHeaderSize, data);
    put32(fixture.bytes, 0x20, static_cast<uint32_t>(data.size()));
    CnmtExtendedMetadataSummary metadata{};
    const auto result = parse(fixture, metadata);
    assert(result.ok());
    assert(metadata.systemUpdateDataVersion == 1);
    assert(metadata.firmwareVariationCount == 2);
    assert(metadata.firmwareVariationMetaCount == 0);
    assert(metadata.extendedDataSizeValidated);
    assert(metadata.nestedExtendedDataValidated);
}

void testSystemUpdateVersionTwoVariationMetadata() {
    const auto data = makeSystemUpdateDataV2({2, 3}, {0, 1});
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kSystemUpdate,
        CnmtExtendedHeaderReader::kSystemUpdateHeaderSize, data);
    put32(fixture.bytes, 0x20, static_cast<uint32_t>(data.size()));
    CnmtExtendedMetadataSummary metadata{};
    const auto result = parse(fixture, metadata);
    assert(result.ok());
    assert(metadata.systemUpdateDataVersion == 2);
    assert(metadata.firmwareVariationCount == 2);
    assert(metadata.firmwareVariationMetaCount == 2);
    assert(metadata.nestedExtendedDataValidated);
}

void testRejectsInvalidSystemUpdateLayouts() {
    auto badVersion = makeSystemUpdateDataV1(1);
    put32(badVersion, 0, 9);
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kSystemUpdate,
        CnmtExtendedHeaderReader::kSystemUpdateHeaderSize, badVersion);
    put32(fixture.bytes, 0x20, static_cast<uint32_t>(badVersion.size()));
    CnmtExtendedMetadataSummary metadata{};
    assert(parse(fixture, metadata).error ==
           CnmtExtendedHeaderError::UnsupportedSystemUpdateVersion);

    auto badFlag = makeSystemUpdateDataV2({1}, {2});
    fixture = makeFixture(
        CnmtExtendedHeaderReader::kSystemUpdate,
        CnmtExtendedHeaderReader::kSystemUpdateHeaderSize, badFlag);
    put32(fixture.bytes, 0x20, static_cast<uint32_t>(badFlag.size()));
    assert(parse(fixture, metadata).error ==
           CnmtExtendedHeaderError::InvalidFirmwareVariationFlag);

    auto truncated = makeSystemUpdateDataV1(1);
    truncated.pop_back();
    fixture = makeFixture(
        CnmtExtendedHeaderReader::kSystemUpdate,
        CnmtExtendedHeaderReader::kSystemUpdateHeaderSize, truncated);
    put32(fixture.bytes, 0x20, static_cast<uint32_t>(truncated.size()));
    assert(parse(fixture, metadata).error ==
           CnmtExtendedHeaderError::LayoutOutOfBounds);
}

void testRejectsFixedHeaderMismatchAndUnknownTypesStayOpaque() {
    auto badHeader = makeFixture(
        CnmtExtendedHeaderReader::kApplication,
        CnmtExtendedHeaderReader::kApplicationHeaderSize);
    CnmtExtendedMetadataSummary metadata{};
    put16(badHeader.bytes, 0x0E, 0x08);
    std::vector<CnmtContentRecord> contents;
    std::vector<CnmtContentMetaRecord> contentMeta;
    const auto reparsed = CnmtReader::parse(
        badHeader.bytes.data(), badHeader.bytes.size(),
        badHeader.summary, contents, contentMeta);
    assert(reparsed.ok());
    assert(parse(badHeader, metadata).error ==
           CnmtExtendedHeaderError::ExtendedHeaderSizeMismatch);

    std::vector<uint8_t> unknownData(9, 0x66);
    auto unknown = makeFixture(0x84, 0, unknownData);
    const auto result = parse(unknown, metadata);
    assert(result.ok());
    assert(!metadata.recognizedType);
    assert(metadata.extendedDataOpaque);
    assert(!metadata.extendedHeaderValidated);
}

void testRejectsMismatchedCnmtLayoutAndInvalidInput() {
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kApplication,
        CnmtExtendedHeaderReader::kApplicationHeaderSize);
    CnmtExtendedMetadataSummary metadata{};
    metadata.patchId = 0xFFFF;
    const auto invalid = CnmtExtendedHeaderReader::parse(
        nullptr, fixture.bytes.size(), fixture.summary, metadata);
    assert(invalid.error == CnmtExtendedHeaderError::InvalidInput);
    assert(metadata.patchId == 0);

    put16(fixture.bytes, 0x10, 1);
    const auto mismatch = parse(fixture, metadata);
    assert(mismatch.error == CnmtExtendedHeaderError::CnmtLayoutMismatch);
}

void testRejectsSystemUpdateVariationCountAboveBound() {
    const auto data = makeSystemUpdateDataV1(
        CnmtExtendedHeaderReader::kMaximumFirmwareVariationCount + 1);
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kSystemUpdate,
        CnmtExtendedHeaderReader::kSystemUpdateHeaderSize, data);
    put32(fixture.bytes, 0x20, static_cast<uint32_t>(data.size()));
    CnmtExtendedMetadataSummary metadata{};
    assert(parse(fixture, metadata).error ==
           CnmtExtendedHeaderError::SystemUpdateCountOutOfRange);
}

void testMapsInvalidNestedPatchDataToLayoutError() {
    const std::vector<uint8_t> data{0};
    auto fixture = makeFixture(
        CnmtExtendedHeaderReader::kPatch,
        CnmtExtendedHeaderReader::kPatchHeaderSize, data);
    put64(fixture.bytes, 0x20, 0x0100ABCD55550000ull);
    put32(fixture.bytes, 0x2C, static_cast<uint32_t>(data.size()));
    CnmtExtendedMetadataSummary metadata{};
    assert(parse(fixture, metadata).error ==
           CnmtExtendedHeaderError::PatchExtendedDataLayoutOutOfBounds);
}

void testSystemUpdateCanOmitItsExtendedHeader() {
    auto fixture = makeFixture(CnmtExtendedHeaderReader::kSystemUpdate, 0);
    CnmtExtendedMetadataSummary metadata{};
    const auto result = parse(fixture, metadata);
    assert(result.ok());
    assert(metadata.recognizedType);
    assert(metadata.extendedHeaderValidated);
    assert(metadata.extendedDataSizeValidated);
    assert(metadata.nestedExtendedDataValidated);
}

} // namespace

int main() {
    testApplicationExtendedHeader();
    testPatchDeclaredExtendedDataSize();
    testAddOnContentExtendedHeader();
    testDeltaDeclaredExtendedDataSize();
    testSystemUpdateVersionOneVariationTable();
    testSystemUpdateVersionTwoVariationMetadata();
    testRejectsInvalidSystemUpdateLayouts();
    testRejectsFixedHeaderMismatchAndUnknownTypesStayOpaque();
    testRejectsMismatchedCnmtLayoutAndInvalidInput();
    testRejectsSystemUpdateVariationCountAboveBound();
    testMapsInvalidNestedPatchDataToLayoutError();
    testSystemUpdateCanOmitItsExtendedHeader();
    return 0;
}
