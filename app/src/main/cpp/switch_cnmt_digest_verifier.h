#pragma once

#include "switch_cnmt_reader.h"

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

    bool ok() const { return error == CnmtDigestError::None; }
};

// Host/development-only helper. To link this wrapper, build the Rust core with
// `--features development-cnmt-digest`. The source is intentionally omitted from
// the Android production shared library: retail CNMT authenticity is established by
// NCA Sign1 and the containing section's HierarchicalSha256 tree.
// Development-form CNMT helper only: verifies the final 0x20-byte digest
// against SHA-256 of the preceding bytes. Retail production CNMT carries the
// digest from its development counterpart, so retail bytes must not be passed
// here for an authenticity decision. Production metadata is authenticated by
// NCA Sign1 plus the containing section's HierarchicalSha256 tree instead.
class CnmtDigestVerifier {
public:
    static constexpr size_t kDigestSize = CnmtReader::kDigestSize;

    static CnmtDigestResult verify(const uint8_t* bytes, size_t size);
};

} // namespace peanuts::content
