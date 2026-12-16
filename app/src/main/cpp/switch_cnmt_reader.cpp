#include "switch_cnmt_reader.h"

#include <algorithm>
#include <new>
#include <utility>

namespace peanuts::content {
namespace {

uint16_t read16(const uint8_t* p) {
    return static_cast<uint16_t>(p[0]) |
           static_cast<uint16_t>(static_cast<uint16_t>(p[1]) << 8u);
}
uint32_t read32(const uint8_t* p) {
    return static_cast<uint32_t>(p[0]) |
           (static_cast<uint32_t>(p[1]) << 8u) |
           (static_cast<uint32_t>(p[2]) << 16u) |
           (static_cast<uint32_t>(p[3]) << 24u);
}
uint64_t read64(const uint8_t* p) {
    return static_cast<uint64_t>(read32(p)) |
           (static_cast<uint64_t>(read32(p + 4)) << 32u);
}
uint64_t read40(const uint8_t* p) {
    uint64_t value = 0;
    for (size_t i = 0; i < 5; ++i)
        value |= static_cast<uint64_t>(p[i]) << (i * 8u);
    return value;
}
bool checkedAdd(size_t a, size_t b, size_t& out) {
    if (b > static_cast<size_t>(-1) - a) return false;
    out = a + b;
    return true;
}
bool checkedMultiply(size_t a, size_t b, size_t& out) {
    if (b != 0 && a > static_cast<size_t>(-1) / b) return false;
    out = a * b;
    return true;
}

} // namespace

CnmtParseResult CnmtReader::parse(
    const uint8_t* bytes, size_t size, CnmtSummary& summary,
    std::vector<CnmtContentRecord>& contents,
    std::vector<CnmtContentMetaRecord>& contentMeta) {
    summary = {};
    contents.clear();
    contentMeta.clear();

    if (bytes == nullptr) return {CnmtError::InvalidInput};
    if (size > kMaximumFileSize) return {CnmtError::FileTooLarge};
    if (size < kHeaderSize + kDigestSize) return {CnmtError::HeaderTooSmall};

    // PackagedContentMetaHeader, target schema includes ContentMetaPlatform
    // (introduced after 16.x); all fields are explicitly little-endian.
    CnmtSummary candidateSummary{};
    candidateSummary.titleId = read64(bytes + 0x00);
    candidateSummary.version = read32(bytes + 0x08);
    candidateSummary.contentMetaType = bytes[0x0C];
    candidateSummary.platform = bytes[0x0D];
    candidateSummary.extendedHeaderSize = read16(bytes + 0x0E);
    const uint16_t contentCount = read16(bytes + 0x10);
    const uint16_t contentMetaCount = read16(bytes + 0x12);
    candidateSummary.attributes = bytes[0x14];
    candidateSummary.requiredDownloadSystemVersion = read32(bytes + 0x18);

    if (contentCount > kMaximumRecordCount ||
        contentMetaCount > kMaximumRecordCount)
        return {CnmtError::CountOutOfRange};

    size_t contentOffset = 0;
    if (!checkedAdd(kHeaderSize, candidateSummary.extendedHeaderSize,
                    contentOffset))
        return {CnmtError::LayoutOutOfBounds};

    size_t contentBytes = 0;
    if (!checkedMultiply(contentCount, kPackagedContentInfoSize, contentBytes))
        return {CnmtError::LayoutOutOfBounds};
    size_t metaOffset = 0;
    if (!checkedAdd(contentOffset, contentBytes, metaOffset))
        return {CnmtError::LayoutOutOfBounds};

    size_t metaBytes = 0;
    if (!checkedMultiply(contentMetaCount, kContentMetaInfoSize, metaBytes))
        return {CnmtError::LayoutOutOfBounds};
    size_t recordsEnd = 0;
    if (!checkedAdd(metaOffset, metaBytes, recordsEnd) ||
        recordsEnd > size - kDigestSize)
        return {CnmtError::LayoutOutOfBounds};

    candidateSummary.contentCount = contentCount;
    candidateSummary.contentMetaCount = contentMetaCount;
    candidateSummary.opaqueExtendedDataBytes = size - kDigestSize - recordsEnd;
    candidateSummary.trailingDigestPresent = true;
    candidateSummary.trailingDigestVerified = false;

    try {
        std::vector<CnmtContentRecord> candidateContents;
        std::vector<CnmtContentMetaRecord> candidateMeta;
        candidateContents.reserve(contentCount);
        candidateMeta.reserve(contentMetaCount);

        for (size_t i = 0; i < contentCount; ++i) {
            const uint8_t* record = bytes + contentOffset +
                                    i * kPackagedContentInfoSize;
            CnmtContentRecord item{};
            std::copy_n(record, item.hash.size(), item.hash.begin());
            std::copy_n(record + 0x20, item.contentId.size(),
                        item.contentId.begin());
            item.size = read40(record + 0x30);
            item.attributes = record[0x35];
            item.contentType = record[0x36];
            item.idOffset = record[0x37];
            candidateContents.push_back(item);
        }

        for (size_t i = 0; i < contentMetaCount; ++i) {
            const uint8_t* record = bytes + metaOffset +
                                    i * kContentMetaInfoSize;
            CnmtContentMetaRecord item{};
            item.id = read64(record);
            item.version = read32(record + 0x08);
            item.contentMetaType = record[0x0C];
            item.attributes = record[0x0D];
            candidateMeta.push_back(item);
        }

        summary = candidateSummary;
        contents.swap(candidateContents);
        contentMeta.swap(candidateMeta);
        return {CnmtError::None};
    } catch (const std::bad_alloc&) {
        summary = {};
        contents.clear();
        contentMeta.clear();
        return {CnmtError::AllocationFailure};
    }
}

} // namespace peanuts::content
