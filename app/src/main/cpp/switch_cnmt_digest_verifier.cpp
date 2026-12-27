#include "switch_cnmt_digest_verifier.h"
#include "peanuts_cnmt_ffi.h"

namespace peanuts::content {
CnmtDigestResult CnmtDigestVerifier::verify(
    const uint8_t* bytes, size_t size) {
    CnmtDigestResult result{};
    const int32_t status = peanuts_cnmt_digest_verify_ex(
        bytes, size, &result.hashedBytes,
        result.calculatedDigest.data(), result.storedDigest.data());
    switch (status) {
        case 0: result.error = CnmtDigestError::None; break;
        case 1: result.error = CnmtDigestError::InvalidInput; break;
        case 2: result.error = CnmtDigestError::FileTooSmall; break;
        case 3: result.error = CnmtDigestError::FileTooLarge; break;
        case 4: result.error = CnmtDigestError::DigestMismatch; break;
        default: result.error = CnmtDigestError::InvalidInput; break;
    }
    return result;
}
} // namespace peanuts::content
