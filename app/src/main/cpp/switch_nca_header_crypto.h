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
    InvalidDecryptedHeader
};

struct NcaHeaderDecryptResult {
    NcaHeaderDecryptError error = NcaHeaderDecryptError::None;
    NcaMainHeaderError parserError = NcaMainHeaderError::None;
    uint8_t formatVersion = 0;
    size_t bytesDecrypted = 0;

    bool ok() const { return error == NcaHeaderDecryptError::None; }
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
    // passes the existing structural parser. NCA RSA signatures and section
    // integrity are deliberately not verified by this operation.
    static NcaHeaderDecryptResult decryptEncryptedRegion(
        const uint8_t* encrypted, size_t encryptedSize,
        const uint8_t* headerKey, size_t headerKeySize,
        uint64_t ncaEntrySize,
        uint8_t* plaintext, size_t plaintextCapacity,
        NcaMainHeaderMetadata& metadata);
};

} // namespace peanuts::content
