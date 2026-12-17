#pragma once

#include "switch_nca_main_header.h"

#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class NcaSectionHeaderHashStatus : uint8_t {
    Verified,
    NoSections,
    InvalidInput,
    HeaderRegionTooSmall,
    MetadataMismatch,
    HashMismatch,
};

struct NcaSectionHeaderHashVerificationResult {
    static constexpr size_t kNoSection = 4;

    NcaSectionHeaderHashStatus status = NcaSectionHeaderHashStatus::InvalidInput;
    size_t sectionCount = 0;
    size_t verifiedCount = 0;
    size_t mismatchedIndex = kNoSection;

    bool verified() const {
        return status == NcaSectionHeaderHashStatus::Verified;
    }
};

// Verifies the four optional 0x200-byte section filesystem headers against
// their signed SHA-256 digests in the decrypted 0x400-byte NCA main header.
// The caller must authenticate Sign1 before trusting the digest table.
NcaSectionHeaderHashVerificationResult verifyNcaSectionHeaderHashes(
    const uint8_t* decryptedHeaderRegion,
    size_t regionSize,
    const NcaMainHeaderMetadata& metadata);

} // namespace peanuts::content
