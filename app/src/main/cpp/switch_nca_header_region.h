#pragma once

#include "switch_pfs0_reader.h"

#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class NcaHeaderRegionError : uint8_t {
    None,
    InvalidDestination,
    BufferTooSmall,
    EntryTooSmall,
    SourceChanged,
    ReadFailed,
};

struct NcaHeaderRegionReadResult {
    NcaHeaderRegionError error = NcaHeaderRegionError::None;
    size_t bytesRead = 0;

    bool ok() const { return error == NcaHeaderRegionError::None; }
};

// Nintendo Switch NCA stores a 0x400-byte main header and four 0x200-byte
// section-header slots in the first 0xC00 bytes. This API copies the encrypted
// region only; it does not decrypt or validate cryptographic authenticity.
class NcaHeaderRegionReader {
public:
    static constexpr size_t kEncryptedRegionSize = 0xC00;

    static NcaHeaderRegionReadResult readEncryptedRegion(
        const ReadOnlyByteSource& nca, uint8_t* destination,
        size_t destinationCapacity);
};

} // namespace peanuts::content
