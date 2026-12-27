#pragma once

#include "switch_nca_main_header.h"

#include <cstddef>
#include <cstdint>

namespace peanuts::content {

enum class NcaHeaderKeyParseError : uint8_t {
    None,
    InvalidInput,
    InputTooLarge,
    MissingHeaderKey,
    DuplicateHeaderKey,
    InvalidHeaderKeyHex
};

struct NcaHeaderKeyParseResult {
    NcaHeaderKeyParseError error = NcaHeaderKeyParseError::None;
    bool ok() const { return error == NcaHeaderKeyParseError::None; }
};

enum class NcaKeyAreaKeyParseError : uint8_t {
    None,
    InvalidInput,
    InputTooLarge,
    InvalidKeyIndex,
    UnsupportedKeyGeneration,
    MissingKey,
    DuplicateKey,
    InvalidKeyHex,
};

struct NcaKeyAreaKeyParseResult {
    NcaKeyAreaKeyParseError error = NcaKeyAreaKeyParseError::None;
    bool ok() const { return error == NcaKeyAreaKeyParseError::None; }
};

// Reads only the application/ocean/system key-area access key selected by
// the NCA key index and effective key generation. The Rust parser maps that
// generation to the zero-based master-key revision (max(generation - 1, 0))
// before selecting the prod.keys suffix. The destination is cleared on entry
// and every failure; unrelated prod.keys values are ignored.
class NcaKeyAreaKeyParser {
public:
    static constexpr size_t kKeyBytes = 16;
    static constexpr size_t kKeyGenerationCount = 32;
    static constexpr size_t kMaximumProdKeysBytes = 1024 * 1024;

    static NcaKeyAreaKeyParseResult parseProdKeys(
        const uint8_t* contents, size_t size,
        uint8_t keyIndex, uint8_t effectiveKeyGeneration,
        uint8_t* keyDestination, size_t keyCapacity);
};

enum class NcaKeyAreaDecryptError : uint8_t {
    None,
    InvalidInput,
    InvalidKeySize,
    EncryptedKeyAreaTooSmall,
    DestinationTooSmall,
};

struct NcaKeyAreaDecryptResult {
    NcaKeyAreaDecryptError error = NcaKeyAreaDecryptError::None;
    bool ok() const { return error == NcaKeyAreaDecryptError::None; }
};

// Atmosphere's NcaReader passes encrypted_key_area + 2 * AES-128 key-size
// to GenerateAesKey for the software AES-CTR key. This helper performs that
// single AES-128 block unwrap; it does not derive key-area access keys from
// master keys and does not handle rights-ID/title keys.
class NcaKeyAreaDecryptor {
public:
    static constexpr size_t kEncryptedKeyAreaSize = 0x100;
    static constexpr size_t kAesCtrKeyOffset = 2 * NcaKeyAreaKeyParser::kKeyBytes;

    static NcaKeyAreaDecryptResult decryptAesCtrKey(
        const uint8_t* encryptedKeyArea, size_t encryptedKeyAreaSize,
        const uint8_t* keyAreaAccessKey, size_t keyAreaAccessKeySize,
        uint8_t* keyDestination, size_t keyCapacity);
};

enum class NcaAesCtrDecryptError : uint8_t {
    None,
    InvalidInput,
    InvalidKeySize,
    OffsetOutOfRange,
};

struct NcaAesCtrDecryptResult {
    NcaAesCtrDecryptError error = NcaAesCtrDecryptError::None;
    bool ok() const { return error == NcaAesCtrDecryptError::None; }
};

// Decrypts an arbitrary byte range from an NCA AES-CTR section in place.
// absoluteNcaOffset is relative to the start of the NCA entry, not the section.
// The IV is [big-endian upperIv][big-endian absoluteNcaOffset / 16].
// Partial-block reads are supported so hash blocks need not align to 16 bytes.
class NcaAesCtrSectionDecryptor {
public:
    static constexpr size_t kKeyBytes = 16;
    static constexpr size_t kBlockBytes = 16;
    static constexpr size_t kUpperIvOffset = 0x140;

    static NcaAesCtrDecryptResult decryptAtOffset(
        uint8_t* bytes, size_t size,
        const uint8_t* key, size_t keySize,
        uint64_t upperIv, uint64_t absoluteNcaOffset);
};

class NcaHeaderKeyParser {
public:
    static constexpr size_t kHeaderKeyBytes = 32;
    static constexpr size_t kMaximumProdKeysBytes = 1024 * 1024;

    // Parses only the header_key entry. Other prod.keys values are ignored.
    // The destination is cleared on entry and on every failure.
    static NcaHeaderKeyParseResult parseProdKeys(
        const uint8_t* contents, size_t size,
        uint8_t* keyDestination, size_t keyCapacity);

    static void clearKey(uint8_t* key, size_t size) noexcept;
};

enum class NcaHeaderDecryptError : uint8_t {
    None,
    InvalidInput,
    InvalidKeySize,
    HeaderRegionTooSmall,
    DestinationTooSmall,
    EntryTooSmall,
    UnsupportedNcaVersion,
    InvalidDecryptedHeader,
    SectionHeaderHashMismatch
};

struct NcaHeaderDecryptResult {
    NcaHeaderDecryptError error = NcaHeaderDecryptError::None;
    NcaMainHeaderError parserError = NcaMainHeaderError::None;
    uint8_t formatVersion = 0;
    size_t bytesDecrypted = 0;
    size_t sectionHeaderHashesVerified = 0;
    uint8_t sectionHeaderHashMismatchIndex = 0xFF;

    bool ok() const { return error == NcaHeaderDecryptError::None; }
};

enum class NcaSectionHeaderHashError : uint8_t {
    None,
    InvalidInput,
    HeaderRegionTooSmall,
    Mismatch
};

struct NcaSectionHeaderHashVerificationResult {
    NcaSectionHeaderHashError error = NcaSectionHeaderHashError::None;
    size_t verifiedCount = 0;
    uint8_t mismatchIndex = 0xFF;
    bool ok() const { return error == NcaSectionHeaderHashError::None; }
};

// Verifies each present 0x200-byte FsHeader against its stored 32-byte
// SHA-256 digest in the decrypted 0xC00-byte NCA header region.
class NcaSectionHeaderHashVerifier {
public:
    static constexpr size_t kRegionSize = 0xC00;
    static constexpr size_t kFsHeaderOffset = 0x400;
    static constexpr size_t kFsHeaderSize = 0x200;
    static constexpr size_t kFsHeaderHashOffset = 0x280;
    static constexpr size_t kFsHeaderHashSize = 0x20;

    static NcaSectionHeaderHashVerificationResult verify(
        const uint8_t* decryptedRegion, size_t regionSize,
        const NcaMainHeaderMetadata& metadata);
};

class NcaHeaderXtsDecryptor {
public:
    static constexpr size_t kSectorSize = 0x200;
    static constexpr size_t kEncryptedHeaderRegionSize = 0xC00;
    static constexpr size_t kHeaderKeyBytes = 32;

    // Decrypts the first six 0x200-byte NCA header sectors with Nintendo's
    // big-endian sector-number tweak. NCA3 uses sector numbers 0..5. NCA2 uses
    // sectors 0 and 1 for the main header and sector 0 for each section header.
    //
    // Output and metadata are committed only after the decrypted main header
    // passes structural validation and each present section header matches its
    // stored SHA-256 digest. Sign1 authenticity and section-data hash trees
    // remain separate verification steps.
    static NcaHeaderDecryptResult decryptEncryptedRegion(
        const uint8_t* encrypted, size_t encryptedSize,
        const uint8_t* headerKey, size_t headerKeySize,
        uint64_t ncaEntrySize,
        uint8_t* plaintext, size_t plaintextCapacity,
        NcaMainHeaderMetadata& metadata);
};

} // namespace peanuts::content
