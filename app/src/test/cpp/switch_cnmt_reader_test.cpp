#include "switch_cnmt_reader.h"

#include <algorithm>
#include <array>
#include <cassert>
#include <cstdint>
#include <vector>

using peanuts::content::CnmtContentMetaRecord;
using peanuts::content::CnmtContentRecord;
using peanuts::content::CnmtError;
using peanuts::content::CnmtReader;
using peanuts::content::CnmtSummary;

namespace {
void put16(std::vector<uint8_t>& b, size_t o, uint16_t v) {
    b[o] = static_cast<uint8_t>(v);
    b[o + 1] = static_cast<uint8_t>(v >> 8u);
}
void put32(std::vector<uint8_t>& b, size_t o, uint32_t v) {
    for (size_t i = 0; i < 4; ++i)
        b[o + i] = static_cast<uint8_t>(v >> (8u * i));
}
void put64(std::vector<uint8_t>& b, size_t o, uint64_t v) {
    for (size_t i = 0; i < 8; ++i)
        b[o + i] = static_cast<uint8_t>(v >> (8u * i));
}
void put40(std::vector<uint8_t>& b, size_t o, uint64_t v) {
    for (size_t i = 0; i < 5; ++i)
        b[o + i] = static_cast<uint8_t>(v >> (8u * i));
}
std::vector<uint8_t> fixture() {
    constexpr size_t header = 0x20, ext = 0x0C, content = 0x38, meta = 0x10, digest = 0x20;
    std::vector<uint8_t> b(header + ext + content + meta + 7 + digest, 0);
    put64(b, 0, 0x0100ABCD12340000ull);
    put32(b, 8, 42);
    b[0x0C] = 0x80;
    b[0x0D] = 1;
    put16(b, 0x0E, ext);
    put16(b, 0x10, 1);
    put16(b, 0x12, 1);
    b[0x14] = 3;
    put32(b, 0x18, 0x12345678);
    put64(b, 0x20, 0x0100ABCD56780000ull); // fixture extended header
    const size_t contentOffset = header + ext;
    for (size_t i = 0; i < 32; ++i) b[contentOffset + i] = static_cast<uint8_t>(i + 1);
    for (size_t i = 0; i < 16; ++i) b[contentOffset + 0x20 + i] = static_cast<uint8_t>(0xA0 + i);
    put40(b, contentOffset + 0x30, 0x0102030405ull);
    b[contentOffset + 0x35] = 0x5A;
    b[contentOffset + 0x36] = 1;
    b[contentOffset + 0x37] = 2;
    const size_t metaOffset = contentOffset + content;
    put64(b, metaOffset, 0x0100ABCD99990000ull);
    put32(b, metaOffset + 8, 7);
    b[metaOffset + 12] = 0x81;
    b[metaOffset + 13] = 2;
    return b;
}
void testParsesBoundedPlaintextStructure() {
    const auto b = fixture();
    CnmtSummary summary{};
    std::vector<CnmtContentRecord> contents;
    std::vector<CnmtContentMetaRecord> meta;
    const auto result = CnmtReader::parse(b.data(), b.size(), summary, contents, meta);
    assert(result.ok());
    assert(summary.titleId == 0x0100ABCD12340000ull);
    assert(summary.version == 42 && summary.contentMetaType == 0x80);
    assert(summary.platform == 1 && summary.extendedHeaderSize == 0x0C);
    assert(summary.contentCount == 1 && summary.contentMetaCount == 1);
    assert(summary.opaqueExtendedDataBytes == 7);
    assert(summary.trailingDigestPresent && !summary.trailingDigestVerified);
    assert(contents.size() == 1 && contents[0].size == 0x0102030405ull);
    assert(contents[0].contentId[0] == 0xA0 && contents[0].contentId[15] == 0xAF);
    assert(contents[0].attributes == 0x5A && contents[0].contentType == 1 &&
           contents[0].idOffset == 2);
    assert(meta.size() == 1 && meta[0].id == 0x0100ABCD99990000ull);
    assert(meta[0].version == 7 && meta[0].contentMetaType == 0x81 &&
           meta[0].attributes == 2);
}
void testRejectsInvalidInputsTransactionally() {
    const auto good = fixture();
    CnmtSummary summary{};
    std::vector<CnmtContentRecord> contents(1);
    std::vector<CnmtContentMetaRecord> meta(1);
    summary.titleId = 99;
    auto result = CnmtReader::parse(nullptr, good.size(), summary, contents, meta);
    assert(result.error == CnmtError::InvalidInput);
    assert(summary.titleId == 0 && contents.empty() && meta.empty());

    result = CnmtReader::parse(good.data(), CnmtReader::kHeaderSize, summary, contents, meta);
    assert(result.error == CnmtError::HeaderTooSmall);

    auto truncated = good;
    truncated.resize(truncated.size() - CnmtReader::kDigestSize - 1);
    result = CnmtReader::parse(truncated.data(), truncated.size(), summary, contents, meta);
    assert(result.error == CnmtError::LayoutOutOfBounds);
    assert(contents.empty() && meta.empty());

    auto excessive = good;
    put16(excessive, 0x10, CnmtReader::kMaximumRecordCount + 1);
    result = CnmtReader::parse(excessive.data(), excessive.size(), summary, contents, meta);
    assert(result.error == CnmtError::CountOutOfRange);

    std::vector<uint8_t> huge(CnmtReader::kMaximumFileSize + 1, 0);
    result = CnmtReader::parse(huge.data(), huge.size(), summary, contents, meta);
    assert(result.error == CnmtError::FileTooLarge);
}
void testRejectsRecordOffsetsBeyondTrailingDigest() {
    auto b = fixture();
    put16(b, 0x0E, 0xFFFF);
    CnmtSummary summary{};
    std::vector<CnmtContentRecord> contents;
    std::vector<CnmtContentMetaRecord> meta;
    const auto result = CnmtReader::parse(b.data(), b.size(), summary, contents, meta);
    assert(result.error == CnmtError::LayoutOutOfBounds);
    assert(contents.empty() && meta.empty());
}
}
int main() {
    testParsesBoundedPlaintextStructure();
    testRejectsInvalidInputsTransactionally();
    testRejectsRecordOffsetsBeyondTrailingDigest();
    return 0;
}
