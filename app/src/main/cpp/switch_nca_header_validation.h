#pragma once

#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class NcaHeaderValidationError : uint8_t {
    None,
    InvalidBuffer,
    BufferTooSmall,
    InvalidMagic,
    UnsupportedDistributionType,
    UnsupportedContentType,
    InvalidContentSize,
};

struct NcaHeaderMetadata {
    uint8_t distributionType = 0;
    uint8_t contentType = 0;
    uint8_t keyGeneration = 0;
    uint8_t keyIndex = 0;
    uint64_t contentSize = 0;
    uint64_t programId = 0;
    uint32_t contentIndex = 0;
    uint32_t sdkAddonVersion = 0;
};

struct NcaHeaderValidationResult {
    NcaHeaderValidationError error = NcaHeaderValidationError::None;
    NcaHeaderMetadata metadata{};

    bool ok() const { return error == NcaHeaderValidationError::None; }
};

// Validates an already-decrypted 0x400-byte NCA main header. This does not
// acquire keys, perform AES-XTS, verify RSA signatures, or validate section
// integrity. The layout and enum values correspond to Atmosphere's NcaHeader.
class NcaHeaderValidator {
public:
    static constexpr size_t kMainHeaderSize = 0x400;

    static NcaHeaderValidationResult validateDecryptedHeader(
        const uint8_t* bytes, size_t size, uint64_t enclosingNcaSize);
};

} // namespace peanuts::content
