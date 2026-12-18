#pragma once

#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class CnmtDigestError : uint8_t {
    None,
    InvalidInput,
    TooSmall,
    DigestMismatch,
};

struct CnmtDigestResult {
    CnmtDigestError error = CnmtDigestError::None;
    bool ok() const { return error == CnmtDigestError::None; }
};

// Packaged CNMT digest is SHA-256 over every byte preceding the final 32-byte
// Digest field, including the packaged header, extended header, records and
// type-specific extended data.
class CnmtTrailingDigestVerifier {
public:
    static constexpr size_t kDigestBytes = 32;
    static constexpr size_t kMinimumBytes = 0x20 + kDigestBytes;

    static CnmtDigestResult verify(const uint8_t* bytes, size_t size);
};

} // namespace peanuts::content
