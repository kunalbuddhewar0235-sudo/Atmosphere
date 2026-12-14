#include "switch_nca_header_validation.h"

#include <array>
#include <cassert>
#include <cstdint>

namespace {
void put32(uint8_t* bytes, size_t offset, uint32_t value) {
    for (size_t i = 0; i < 4; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}
void put64(uint8_t* bytes, size_t offset, uint64_t value) {
    put32(bytes, offset, static_cast<uint32_t>(value));
    put32(bytes, offset + 4, static_cast<uint32_t>(value >> 32u));
}
std::array<uint8_t, peanuts::content::NcaHeaderValidator::kMainHeaderSize>
makeHeader() {
    std::array<uint8_t, peanuts::content::NcaHeaderValidator::kMainHeaderSize> bytes{};
    bytes[0x200] = 'N'; bytes[0x201] = 'C';
    bytes[0x202] = 'A'; bytes[0x203] = '3';
    bytes[0x204] = 1; // GameCard distribution
    bytes[0x205] = 0; // Program content
    bytes[0x206] = 7; // Opaque key-generation metadata
    bytes[0x207] = 1; // Opaque key-index metadata
    put64(bytes.data(), 0x208, 0x800);
    put64(bytes.data(), 0x210, 0x0100000000010000ULL);
    put32(bytes.data(), 0x218, 3);
    put32(bytes.data(), 0x21C, 0x000B0000);
    return bytes;
}
}

int main() {
    using peanuts::content::NcaHeaderValidationError;
    using peanuts::content::NcaHeaderValidator;

    auto bytes = makeHeader();
    auto result = NcaHeaderValidator::validateDecryptedHeader(
        bytes.data(), bytes.size(), 0x1000);
    assert(result.ok());
    assert(result.metadata.distributionType == 1);
    assert(result.metadata.contentType == 0);
    assert(result.metadata.keyGeneration == 7);
    assert(result.metadata.keyIndex == 1);
    assert(result.metadata.contentSize == 0x800);
    assert(result.metadata.programId == 0x0100000000010000ULL);
    assert(result.metadata.contentIndex == 3);
    assert(result.metadata.sdkAddonVersion == 0x000B0000);

    result = NcaHeaderValidator::validateDecryptedHeader(nullptr, bytes.size(), 0x1000);
    assert(result.error == NcaHeaderValidationError::InvalidBuffer);

    result = NcaHeaderValidator::validateDecryptedHeader(bytes.data(), 0x3FF, 0x1000);
    assert(result.error == NcaHeaderValidationError::BufferTooSmall);

    bytes[0x203] = '2';
    result = NcaHeaderValidator::validateDecryptedHeader(bytes.data(), bytes.size(), 0x1000);
    assert(result.error == NcaHeaderValidationError::InvalidMagic);
    bytes = makeHeader();

    bytes[0x204] = 2;
    result = NcaHeaderValidator::validateDecryptedHeader(bytes.data(), bytes.size(), 0x1000);
    assert(result.error == NcaHeaderValidationError::UnsupportedDistributionType);
    bytes = makeHeader();

    bytes[0x205] = 6;
    result = NcaHeaderValidator::validateDecryptedHeader(bytes.data(), bytes.size(), 0x1000);
    assert(result.error == NcaHeaderValidationError::UnsupportedContentType);
    bytes = makeHeader();

    put64(bytes.data(), 0x208, 0);
    result = NcaHeaderValidator::validateDecryptedHeader(bytes.data(), bytes.size(), 0x1000);
    assert(result.error == NcaHeaderValidationError::InvalidContentSize);
    bytes = makeHeader();

    put64(bytes.data(), 0x208, 0x1001);
    result = NcaHeaderValidator::validateDecryptedHeader(bytes.data(), bytes.size(), 0x1000);
    assert(result.error == NcaHeaderValidationError::InvalidContentSize);
    return 0;
}
