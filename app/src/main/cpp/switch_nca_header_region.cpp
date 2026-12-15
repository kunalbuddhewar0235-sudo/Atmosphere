#include "switch_nca_header_region.h"

#include <array>
#include <cstring>

namespace peanuts::content {

NcaHeaderRegionReadResult NcaHeaderRegionReader::readEncryptedRegion(
    const ReadOnlyByteSource& nca, uint8_t* destination,
    size_t destinationCapacity) {
    if (!nca.isStable())
        return {NcaHeaderRegionError::SourceChanged, 0};
    if (destination == nullptr)
        return {NcaHeaderRegionError::InvalidDestination, 0};
    if (destinationCapacity < kEncryptedRegionSize)
        return {NcaHeaderRegionError::BufferTooSmall, 0};

    const uint64_t sourceSize = nca.size();
    if (sourceSize < kEncryptedRegionSize)
        return {NcaHeaderRegionError::EntryTooSmall, 0};

    // Keep the caller's buffer untouched unless the complete bounded read
    // succeeds and the source retains its original size.
    std::array<uint8_t, kEncryptedRegionSize> candidate{};
    if (!nca.readAt(0, candidate.data(), candidate.size())) {
        return {!nca.isStable() || nca.size() != sourceSize
            ? NcaHeaderRegionError::SourceChanged
            : NcaHeaderRegionError::ReadFailed, 0};
    }
    if (!nca.isStable() || nca.size() != sourceSize)
        return {NcaHeaderRegionError::SourceChanged, 0};

    std::memcpy(destination, candidate.data(), candidate.size());
    return {NcaHeaderRegionError::None, candidate.size()};
}

} // namespace peanuts::content
