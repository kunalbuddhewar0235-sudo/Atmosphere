#pragma once

#include "switch_cnmt_reader.h"

#include <array>
#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class CnmtDigestError : uint8_t {
    None,
    InvalidInput,
    FileTooSmall,
    FileTooLarge,
    DigestMismatch,
};

struct CnmtDigestResult {
    CnmtDigestError error = CnmtDigestError::None;
    size_t hashedBytes = 0;
    std::array<uint8_t, CnmtReader::kDigestSize> calculatedDigest{};
    std::array<uint8_t, CnmtReader::kDigestSize> storedDigest{};

    bool ok() const { return error == CnmtDigestError::None; }
};

// Verifies the final 0x20-byte SHA-256 digest against SHA-256 of every
// preceding CNMT byte, including the header, extended header, records and
// type-specific extended data. The digest field itself is excluded.
// The caller must first establish that the CNMT bytes are plaintext and
// belong to a verified NCA section.
class CnmtDigestVerifier {
public:
    static constexpr size_t kDigestSize = CnmtReader::kDigestSize;

    static CnmtDigestResult verify(const uint8_t* bytes, size_t size);
};

} // namespace peanuts::content
