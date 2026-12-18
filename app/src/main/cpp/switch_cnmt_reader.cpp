#include "switch_cnmt_reader.h"
#include "peanuts_cnmt_ffi.h"

#include <new>
#include <utility>

namespace peanuts::content {
namespace {

CnmtError translateError(std::int32_t status) {
    switch (status) {
        case 0: return CnmtError::None;
        case -1: return CnmtError::InvalidInput;
        case -2: return CnmtError::FileTooLarge;
        case -3: return CnmtError::HeaderTooSmall;
        case -4: return CnmtError::CountOutOfRange;
        case -5: return CnmtError::LayoutOutOfBounds;
        case -6: return CnmtError::OutputCapacityTooSmall;
        default: return CnmtError::InvalidInput;
    }
}

CnmtSummary convertSummary(const PeanutsCnmtSummaryFfi& value) {
    CnmtSummary output{};
    output.titleId = value.title_id;
    output.version = value.version;
    output.contentMetaType = value.content_meta_type;
    output.platform = value.platform;
    output.extendedHeaderSize = value.extended_header_size;
    output.attributes = value.attributes;
    output.requiredDownloadSystemVersion = value.required_download_system_version;
    output.contentCount = value.content_count;
    output.contentMetaCount = value.content_meta_count;
    output.opaqueExtendedDataBytes = value.opaque_extended_data_bytes;
    output.trailingDigestPresent = value.trailing_digest_present != 0;
    output.trailingDigestVerified = value.trailing_digest_verified != 0;
    return output;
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

    PeanutsCnmtSummaryFfi parsedSummary{};
    size_t requiredContentCount = 0;
    size_t requiredMetaCount = 0;

    // First pass validates the complete layout and reports exact output sizes.
    // A capacity failure is expected when the CNMT contains records; Rust has
    // not modified either output array at this point.
    const std::int32_t sizingStatus = peanuts_cnmt_parse(
        bytes, size, &parsedSummary,
        nullptr, 0, &requiredContentCount,
        nullptr, 0, &requiredMetaCount);
    if (sizingStatus != 0 && sizingStatus != -6)
        return {translateError(sizingStatus)};

    try {
        std::vector<CnmtContentRecord> parsedContents(requiredContentCount);
        std::vector<CnmtContentMetaRecord> parsedContentMeta(requiredMetaCount);

        const std::int32_t parseStatus = peanuts_cnmt_parse(
            bytes, size, &parsedSummary,
            nullptr, 0, nullptr, nullptr, 0, nullptr);
        // The second pass is issued below with writable caller-owned arrays.
        // This guard catches an unexpected source/layout change between passes
        // without exposing partial output to callers.
        if (parseStatus != 0 && parseStatus != -6)
            return {translateError(parseStatus)};

        std::vector<PeanutsCnmtContentRecordFfi> ffiContents(requiredContentCount);
        std::vector<PeanutsCnmtContentMetaRecordFfi> ffiMeta(requiredMetaCount);
        const std::int32_t fillStatus = peanuts_cnmt_parse(
            bytes, size, &parsedSummary,
            ffiContents.empty() ? nullptr : ffiContents.data(), ffiContents.size(),
            &requiredContentCount,
            ffiMeta.empty() ? nullptr : ffiMeta.data(), ffiMeta.size(),
            &requiredMetaCount);
        if (fillStatus != 0)
            return {translateError(fillStatus)};

        for (size_t i = 0; i < requiredContentCount; ++i) {
            std::copy_n(ffiContents[i].hash, parsedContents[i].hash.size(),
                        parsedContents[i].hash.begin());
            std::copy_n(ffiContents[i].content_id, parsedContents[i].contentId.size(),
                        parsedContents[i].contentId.begin());
            parsedContents[i].size = ffiContents[i].size;
            parsedContents[i].attributes = ffiContents[i].attributes;
            parsedContents[i].contentType = ffiContents[i].content_type;
            parsedContents[i].idOffset = ffiContents[i].id_offset;
        }
        for (size_t i = 0; i < requiredMetaCount; ++i) {
            parsedContentMeta[i].id = ffiMeta[i].id;
            parsedContentMeta[i].version = ffiMeta[i].version;
            parsedContentMeta[i].contentMetaType = ffiMeta[i].content_meta_type;
            parsedContentMeta[i].attributes = ffiMeta[i].attributes;
        }

        summary = convertSummary(parsedSummary);
        contents.swap(parsedContents);
        contentMeta.swap(parsedContentMeta);
        return {CnmtError::None};
    } catch (const std::bad_alloc&) {
        summary = {};
        contents.clear();
        contentMeta.clear();
        return {CnmtError::AllocationFailure};
    }
}

} // namespace peanuts::content
