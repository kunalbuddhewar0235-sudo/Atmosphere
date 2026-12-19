#include "switch_nca_section_integrity.h"
#include "peanuts_nca_ffi.h"

namespace {

struct ReadCallbackContext {
    peanuts::content::NcaSectionReadAt read_at;
    void* context;
};

} // namespace

extern "C" std::uint8_t peanuts_nca_section_read_at_bridge(
    void* opaque,
    std::uint64_t offset,
    std::uint8_t* destination,
    std::size_t size) {
    if (opaque == nullptr) return 0;
    auto* const bridge = static_cast<ReadCallbackContext*>(opaque);
    if (bridge->read_at == nullptr) return 0;
    return bridge->read_at(bridge->context, offset, destination, size) ? 1u : 0u;
}

namespace peanuts::content {

static_assert(sizeof(NcaFileSystemInfo) == sizeof(PeanutsNcaFileSystemInfoFfi));
static_assert(static_cast<int>(NcaSectionIntegrityError::DataHashMismatch) == 20);

NcaSectionIntegrityResult NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
    const uint8_t* fsHeader, size_t fsHeaderSize,
    const NcaFileSystemInfo& fsInfo, uint64_t ncaEntrySize,
    NcaSectionReadAt readAt, void* readContext,
    bool aesCtrPlaintextReads) {
    const PeanutsNcaFileSystemInfoFfi ffiInfo{
        fsInfo.startSector,
        fsInfo.endSector,
        fsInfo.hashSectors,
        fsInfo.reserved,
    };
    ReadCallbackContext callbackContext{readAt, readContext};
    PeanutsNcaSectionIntegrityResultFfi ffiResult{};

    const PeanutsNcaSectionReadAtFfi callback =
        readAt == nullptr ? nullptr : &peanuts_nca_section_read_at_bridge;
    const int32_t status = peanuts_nca_section_integrity_verify(
        fsHeader,
        fsHeaderSize,
        &ffiInfo,
        ncaEntrySize,
        callback,
        &callbackContext,
        aesCtrPlaintextReads ? 1u : 0u,
        &ffiResult);

    NcaSectionIntegrityResult result{};
    const int32_t mappedStatus =
        status >= static_cast<int32_t>(NcaSectionIntegrityError::None) &&
        status <= static_cast<int32_t>(NcaSectionIntegrityError::DataHashMismatch)
            ? status
            : static_cast<int32_t>(NcaSectionIntegrityError::InvalidInput);
    result.error = static_cast<NcaSectionIntegrityError>(mappedStatus);
    result.blocksVerified = ffiResult.blocks_verified;
    result.mismatchBlockIndex = ffiResult.mismatch_block_index;
    result.sectionOffsetBytes = ffiResult.section_offset_bytes;
    result.dataOffsetBytes = ffiResult.data_offset_bytes;
    result.dataSizeBytes = ffiResult.data_size_bytes;
    return result;
}

} // namespace peanuts::content
