#pragma once

#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class NcaSign1VerificationStatus : uint8_t {
    Verified,
    InvalidInput,
    HeaderTooSmall,
    UnsupportedKeyGeneration,
    SignatureMismatch
};

// Verifies the NCA header Sign1 with the production public moduli used by
// Atmosphère's VerifySign1Prod callback. Only a decrypted NcaHeader is read.
NcaSign1VerificationStatus verifyProductionNcaHeaderSign1(
    const uint8_t* decryptedHeader, size_t headerSize);

} // namespace peanuts::content
