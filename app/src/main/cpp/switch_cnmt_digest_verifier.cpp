#include "switch_cnmt_digest_verifier.h"

#include <array>

#include <vapours/crypto/crypto_sha256_generator.hpp>

namespace peanuts::content {
namespace {

bool constantTimeEqual(
    const uint8_t* lhs, const uint8_t* rhs, size_t size) {
    uint8_t difference = 0;
    for (size_t i = 0; i < size; ++i)
        difference = static_cast<uint8_t>(difference | (lhs[i] ^ rhs[i]));
    return difference == 0;
}

} // namespace

CnmtDigestResult CnmtDigestVerifier::verify(
    const uint8_t* bytes, size_t size) {
    if (bytes == nullptr)
        return {CnmtDigestError::InvalidInput, 0};
    if (size > CnmtReader::kMaximumFileSize)
        return {CnmtDigestError::FileTooLarge, 0};
    if (size < CnmtReader::kHeaderSize + kDigestSize)
        return {CnmtDigestError::FileTooSmall, 0};

    const size_t hashedBytes = size - kDigestSize;
    std::array<uint8_t, kDigestSize> calculated{};
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes, hashedBytes);
    generator.GetHash(calculated.data(), calculated.size());

    const bool matches = constantTimeEqual(
        calculated.data(), bytes + hashedBytes, calculated.size());
    // The computed digest is not secret, but clear the temporary regardless.
    volatile uint8_t* clear = calculated.data();
    for (size_t i = 0; i < calculated.size(); ++i) clear[i] = 0;

    return {
        matches ? CnmtDigestError::None : CnmtDigestError::DigestMismatch,
        hashedBytes
    };
}

} // namespace peanuts::content
