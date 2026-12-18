#include "switch_cnmt_digest_verifier.h"

#include <array>

#include <vapours/crypto/crypto_sha256_generator.hpp>

namespace peanuts::content {

CnmtDigestResult CnmtTrailingDigestVerifier::verify(
    const uint8_t* bytes, size_t size) {
    if (bytes == nullptr) return {CnmtDigestError::InvalidInput};
    if (size < kMinimumBytes) return {CnmtDigestError::TooSmall};

    std::array<uint8_t, kDigestBytes> calculated{};
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes, size - kDigestBytes);
    generator.GetHash(calculated.data(), calculated.size());

    uint8_t difference = 0;
    const uint8_t* expected = bytes + size - kDigestBytes;
    for (size_t i = 0; i < kDigestBytes; ++i)
        difference |= static_cast<uint8_t>(calculated[i] ^ expected[i]);
    return difference == 0
        ? CnmtDigestResult{CnmtDigestError::None}
        : CnmtDigestResult{CnmtDigestError::DigestMismatch};
}

} // namespace peanuts::content
