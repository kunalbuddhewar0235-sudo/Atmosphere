#include "switch_nca_main_header.h"
#include "peanuts_nca_ffi.h"

namespace peanuts::content {
namespace {

NcaMainHeaderError translateMainHeaderError(std::int32_t status) {
    if (status >= static_cast<std::int32_t>(NcaMainHeaderError::None) &&
        status <= static_cast<std::int32_t>(NcaMainHeaderError::OverlappingSections)) {
        return static_cast<NcaMainHeaderError>(status);
    }
    return NcaMainHeaderError::InvalidBuffer;
}

} // namespace

static_assert(sizeof(NcaFileSystemInfo) == sizeof(PeanutsNcaFileSystemInfoFfi));
static_assert(offsetof(NcaFileSystemInfo, startSector) == offsetof(PeanutsNcaFileSystemInfoFfi, start_sector));
static_assert(offsetof(NcaFileSystemInfo, endSector) == offsetof(PeanutsNcaFileSystemInfoFfi, end_sector));
static_assert(offsetof(NcaFileSystemInfo, hashSectors) == offsetof(PeanutsNcaFileSystemInfoFfi, hash_sectors));
static_assert(offsetof(NcaFileSystemInfo, reserved) == offsetof(PeanutsNcaFileSystemInfoFfi, reserved));
static_assert(sizeof(PeanutsNcaMainHeaderMetadataFfi) == 120);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, content_size) == 8);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, program_id) == 16);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, content_index) == 24);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, sdk_addon_version) == 28);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, has_rights_id) == 32);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, section_count) == 36);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, rights_id) == 40);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, file_systems) == 56);
static_assert(static_cast<int>(NcaMainHeaderError::OverlappingSections) == 13);

NcaMainHeaderParseResult NcaMainHeaderParser::parseDecryptedHeader(
    const uint8_t* header, size_t headerSize,
    uint64_t ncaEntrySize, NcaMainHeaderMetadata& output) {
    PeanutsNcaMainHeaderMetadataFfi parsed{};
    const std::int32_t status = peanuts_nca_main_header_parse_decrypted(
        header, headerSize, ncaEntrySize, &parsed);
    const NcaMainHeaderError error = translateMainHeaderError(status);
    if (error != NcaMainHeaderError::None) {
        return {error};
    }

    NcaMainHeaderMetadata candidate{};
    candidate.formatVersion = parsed.format_version;
    candidate.distributionType = parsed.distribution_type;
    candidate.contentType = parsed.content_type;
    candidate.keyGeneration = parsed.key_generation;
    candidate.keyGeneration2 = parsed.key_generation2;
    candidate.properKeyGeneration = parsed.proper_key_generation;
    candidate.keyIndex = parsed.key_index;
    candidate.headerSignatureKeyGeneration = parsed.header_signature_key_generation;
    candidate.contentSize = parsed.content_size;
    candidate.programId = parsed.program_id;
    candidate.contentIndex = parsed.content_index;
    candidate.sdkAddonVersion = parsed.sdk_addon_version;
    candidate.hasRightsId = parsed.has_rights_id != 0;
    candidate.sectionCount = parsed.section_count;

    for (size_t index = 0; index < candidate.rightsId.size(); ++index) {
        candidate.rightsId[index] = parsed.rights_id[index];
    }
    for (size_t index = 0; index < candidate.fileSystems.size(); ++index) {
        const auto& source = parsed.file_systems[index];
        candidate.fileSystems[index] = {
            source.start_sector,
            source.end_sector,
            source.hash_sectors,
            source.reserved,
        };
    }

    output = candidate;
    return {NcaMainHeaderError::None};
}

} // namespace peanuts::content
