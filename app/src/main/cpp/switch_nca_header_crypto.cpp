#include "switch_nca_header_crypto.h"

#include <algorithm>
#include <array>
#include <cstring>
#include <limits>
#include <string_view>

#include <vapours/crypto/crypto_sha256_generator.hpp>

namespace peanuts::content {
namespace {

constexpr uint8_t kSbox[256] = {
    0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
    0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
    0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
    0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
    0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
    0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
    0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
    0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
    0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
    0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
    0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
    0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
    0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
    0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
    0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
    0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16
};

constexpr uint8_t kInverseSbox[256] = {
    0x52,0x09,0x6a,0xd5,0x30,0x36,0xa5,0x38,0xbf,0x40,0xa3,0x9e,0x81,0xf3,0xd7,0xfb,
    0x7c,0xe3,0x39,0x82,0x9b,0x2f,0xff,0x87,0x34,0x8e,0x43,0x44,0xc4,0xde,0xe9,0xcb,
    0x54,0x7b,0x94,0x32,0xa6,0xc2,0x23,0x3d,0xee,0x4c,0x95,0x0b,0x42,0xfa,0xc3,0x4e,
    0x08,0x2e,0xa1,0x66,0x28,0xd9,0x24,0xb2,0x76,0x5b,0xa2,0x49,0x6d,0x8b,0xd1,0x25,
    0x72,0xf8,0xf6,0x64,0x86,0x68,0x98,0x16,0xd4,0xa4,0x5c,0xcc,0x5d,0x65,0xb6,0x92,
    0x6c,0x70,0x48,0x50,0xfd,0xed,0xb9,0xda,0x5e,0x15,0x46,0x57,0xa7,0x8d,0x9d,0x84,
    0x90,0xd8,0xab,0x00,0x8c,0xbc,0xd3,0x0a,0xf7,0xe4,0x58,0x05,0xb8,0xb3,0x45,0x06,
    0xd0,0x2c,0x1e,0x8f,0xca,0x3f,0x0f,0x02,0xc1,0xaf,0xbd,0x03,0x01,0x13,0x8a,0x6b,
    0x3a,0x91,0x11,0x41,0x4f,0x67,0xdc,0xea,0x97,0xf2,0xcf,0xce,0xf0,0xb4,0xe6,0x73,
    0x96,0xac,0x74,0x22,0xe7,0xad,0x35,0x85,0xe2,0xf9,0x37,0xe8,0x1c,0x75,0xdf,0x6e,
    0x47,0xf1,0x1a,0x71,0x1d,0x29,0xc5,0x89,0x6f,0xb7,0x62,0x0e,0xaa,0x18,0xbe,0x1b,
    0xfc,0x56,0x3e,0x4b,0xc6,0xd2,0x79,0x20,0x9a,0xdb,0xc0,0xfe,0x78,0xcd,0x5a,0xf4,
    0x1f,0xdd,0xa8,0x33,0x88,0x07,0xc7,0x31,0xb1,0x12,0x10,0x59,0x27,0x80,0xec,0x5f,
    0x60,0x51,0x7f,0xa9,0x19,0xb5,0x4a,0x0d,0x2d,0xe5,0x7a,0x9f,0x93,0xc9,0x9c,0xef,
    0xa0,0xe0,0x3b,0x4d,0xae,0x2a,0xf5,0xb0,0xc8,0xeb,0xbb,0x3c,0x83,0x53,0x99,0x61,
    0x17,0x2b,0x04,0x7e,0xba,0x77,0xd6,0x26,0xe1,0x69,0x14,0x63,0x55,0x21,0x0c,0x7d
};

void secureClear(void* data, size_t size) noexcept {
    volatile uint8_t* bytes = static_cast<volatile uint8_t*>(data);
    for (size_t i = 0; i < size; ++i) bytes[i] = 0;
}

bool isSpace(char value) {
    return value == ' ' || value == '\t' || value == '\r' ||
           value == '\v' || value == '\f';
}

std::string_view trim(std::string_view value) {
    while (!value.empty() && isSpace(value.front())) value.remove_prefix(1);
    while (!value.empty() && isSpace(value.back())) value.remove_suffix(1);
    return value;
}

int hexDigit(char value) {
    if (value >= '0' && value <= '9') return value - '0';
    if (value >= 'a' && value <= 'f') return value - 'a' + 10;
    if (value >= 'A' && value <= 'F') return value - 'A' + 10;
    return -1;
}

uint8_t xtime(uint8_t value) {
    return static_cast<uint8_t>((value << 1u) ^ ((value & 0x80u) ? 0x1Bu : 0u));
}

uint8_t multiply(uint8_t a, uint8_t b) {
    uint8_t result = 0;
    for (unsigned bit = 0; bit < 8; ++bit) {
        if ((b & 1u) != 0) result ^= a;
        a = xtime(a);
        b = static_cast<uint8_t>(b >> 1u);
    }
    return result;
}

class Aes128 {
public:
    explicit Aes128(const uint8_t* key) {
        std::memcpy(roundKeys_.data(), key, 16);
        uint8_t rcon = 1;
        for (size_t offset = 16; offset < roundKeys_.size(); offset += 4) {
            uint8_t word[4] = {
                roundKeys_[offset - 4], roundKeys_[offset - 3],
                roundKeys_[offset - 2], roundKeys_[offset - 1]
            };
            if ((offset % 16u) == 0) {
                const uint8_t first = word[0];
                word[0] = static_cast<uint8_t>(kSbox[word[1]] ^ rcon);
                word[1] = kSbox[word[2]];
                word[2] = kSbox[word[3]];
                word[3] = kSbox[first];
                rcon = xtime(rcon);
            }
            for (size_t i = 0; i < 4; ++i)
                roundKeys_[offset + i] =
                    static_cast<uint8_t>(roundKeys_[offset - 16 + i] ^ word[i]);
            secureClear(word, sizeof(word));
        }
    }

    ~Aes128() { secureClear(roundKeys_.data(), roundKeys_.size()); }

    Aes128(const Aes128&) = delete;
    Aes128& operator=(const Aes128&) = delete;

    void encryptBlock(const uint8_t* input, uint8_t* output) const {
        uint8_t state[16];
        std::memcpy(state, input, sizeof(state));
        addRoundKey(state, 0);
        for (size_t round = 1; round < 10; ++round) {
            substitute(state, kSbox);
            shiftRows(state, false);
            mixColumns(state, false);
            addRoundKey(state, round);
        }
        substitute(state, kSbox);
        shiftRows(state, false);
        addRoundKey(state, 10);
        std::memcpy(output, state, sizeof(state));
        secureClear(state, sizeof(state));
    }

    void decryptBlock(const uint8_t* input, uint8_t* output) const {
        uint8_t state[16];
        std::memcpy(state, input, sizeof(state));
        addRoundKey(state, 10);
        for (size_t round = 9; round > 0; --round) {
            shiftRows(state, true);
            substitute(state, kInverseSbox);
            addRoundKey(state, round);
            mixColumns(state, true);
        }
        shiftRows(state, true);
        substitute(state, kInverseSbox);
        addRoundKey(state, 0);
        std::memcpy(output, state, sizeof(state));
        secureClear(state, sizeof(state));
    }

private:
    void addRoundKey(uint8_t* state, size_t round) const {
        const size_t offset = round * 16u;
        for (size_t i = 0; i < 16; ++i) state[i] ^= roundKeys_[offset + i];
    }

    static void substitute(uint8_t* state, const uint8_t* table) {
        for (size_t i = 0; i < 16; ++i) state[i] = table[state[i]];
    }

    static void shiftRows(uint8_t* state, bool inverse) {
        uint8_t copy[16];
        std::memcpy(copy, state, sizeof(copy));
        for (size_t row = 0; row < 4; ++row) {
            for (size_t column = 0; column < 4; ++column) {
                const size_t sourceColumn = inverse
                    ? (column + 4u - row) % 4u
                    : (column + row) % 4u;
                state[row + 4u * column] = copy[row + 4u * sourceColumn];
            }
        }
        secureClear(copy, sizeof(copy));
    }

    static void mixColumns(uint8_t* state, bool inverse) {
        for (size_t column = 0; column < 4; ++column) {
            uint8_t* p = state + column * 4u;
            const uint8_t a = p[0], b = p[1], c = p[2], d = p[3];
            if (!inverse) {
                p[0] = static_cast<uint8_t>(multiply(a,2) ^ multiply(b,3) ^ c ^ d);
                p[1] = static_cast<uint8_t>(a ^ multiply(b,2) ^ multiply(c,3) ^ d);
                p[2] = static_cast<uint8_t>(a ^ b ^ multiply(c,2) ^ multiply(d,3));
                p[3] = static_cast<uint8_t>(multiply(a,3) ^ b ^ c ^ multiply(d,2));
            } else {
                p[0] = static_cast<uint8_t>(multiply(a,14) ^ multiply(b,11) ^ multiply(c,13) ^ multiply(d,9));
                p[1] = static_cast<uint8_t>(multiply(a,9) ^ multiply(b,14) ^ multiply(c,11) ^ multiply(d,13));
                p[2] = static_cast<uint8_t>(multiply(a,13) ^ multiply(b,9) ^ multiply(c,14) ^ multiply(d,11));
                p[3] = static_cast<uint8_t>(multiply(a,11) ^ multiply(b,13) ^ multiply(c,9) ^ multiply(d,14));
            }
        }
    }

    std::array<uint8_t, 176> roundKeys_{};
};

void multiplyXtsTweak(uint8_t tweak[16]) {
    // Atmosphere's XTS implementation treats the tweak as a little-endian
    // polynomial; the NCA sector number itself is supplied big-endian.
    const bool reduce = (tweak[15] & 0x80u) != 0;
    for (size_t i = 15; i > 0; --i) {
        tweak[i] = static_cast<uint8_t>(
            (tweak[i] << 1u) | (tweak[i - 1u] >> 7u));
    }
    tweak[0] = static_cast<uint8_t>(tweak[0] << 1u);
    if (reduce) tweak[0] ^= 0x87u;
}

void decryptXtsSector(
    const uint8_t* ciphertext, uint8_t* plaintext,
    const uint8_t* key1, const uint8_t* key2,
    uint64_t sectorNumber) {
    Aes128 dataCipher(key1);
    Aes128 tweakCipher(key2);
    uint8_t iv[16]{};
    for (size_t i = 0; i < 8; ++i) {
        iv[8u + i] = static_cast<uint8_t>(
            sectorNumber >> ((7u - i) * 8u));
    }

    uint8_t tweak[16];
    tweakCipher.encryptBlock(iv, tweak);
    for (size_t offset = 0; offset < NcaHeaderXtsDecryptor::kSectorSize;
         offset += 16u) {
        uint8_t block[16];
        uint8_t decrypted[16];
        for (size_t i = 0; i < 16; ++i) block[i] = ciphertext[offset + i] ^ tweak[i];
        dataCipher.decryptBlock(block, decrypted);
        for (size_t i = 0; i < 16; ++i) plaintext[offset + i] = decrypted[i] ^ tweak[i];
        multiplyXtsTweak(tweak);
        secureClear(block, sizeof(block));
        secureClear(decrypted, sizeof(decrypted));
    }

    secureClear(iv, sizeof(iv));
    secureClear(tweak, sizeof(tweak));
}

bool hasMagic(const uint8_t* bytes, const char* magic) {
    return std::memcmp(bytes, magic, 4) == 0;
}

bool hashesEqual(const uint8_t* lhs, const uint8_t* rhs, size_t size) {
    uint8_t difference = 0;
    for (size_t i = 0; i < size; ++i)
        difference = static_cast<uint8_t>(difference | (lhs[i] ^ rhs[i]));
    return difference == 0;
}

} // namespace

void NcaHeaderKeyParser::clearKey(uint8_t* key, size_t size) noexcept {
    if (key != nullptr) secureClear(key, size);
}

NcaHeaderKeyParseResult NcaHeaderKeyParser::parseProdKeys(
    const uint8_t* contents, size_t size,
    uint8_t* keyDestination, size_t keyCapacity) {
    if (keyDestination != nullptr) clearKey(keyDestination, keyCapacity);
    if (contents == nullptr || keyDestination == nullptr ||
        keyCapacity < kHeaderKeyBytes)
        return {NcaHeaderKeyParseError::InvalidInput};
    if (size > kMaximumProdKeysBytes)
        return {NcaHeaderKeyParseError::InputTooLarge};

    bool found = false;
    size_t position = 0;
    while (position < size) {
        size_t lineEnd = position;
        while (lineEnd < size && contents[lineEnd] != '\n') ++lineEnd;
        const auto* rawLine = reinterpret_cast<const char*>(contents + position);
        std::string_view line(rawLine, lineEnd - position);
        line = trim(line);

        if (!line.empty() && line.front() != '#') {
            const size_t equals = line.find('=');
            const std::string_view name = trim(
                equals == std::string_view::npos ? line : line.substr(0, equals));
            if (name == "header_key") {
                if (found) {
                    clearKey(keyDestination, keyCapacity);
                    return {NcaHeaderKeyParseError::DuplicateHeaderKey};
                }
                found = true;
                if (equals == std::string_view::npos) {
                    clearKey(keyDestination, keyCapacity);
                    return {NcaHeaderKeyParseError::InvalidHeaderKeyHex};
                }
                const std::string_view value = trim(line.substr(equals + 1u));
                if (value.size() != kHeaderKeyBytes * 2u) {
                    clearKey(keyDestination, keyCapacity);
                    return {NcaHeaderKeyParseError::InvalidHeaderKeyHex};
                }
                for (size_t i = 0; i < kHeaderKeyBytes; ++i) {
                    const int high = hexDigit(value[i * 2u]);
                    const int low = hexDigit(value[i * 2u + 1u]);
                    if (high < 0 || low < 0) {
                        clearKey(keyDestination, keyCapacity);
                        return {NcaHeaderKeyParseError::InvalidHeaderKeyHex};
                    }
                    keyDestination[i] = static_cast<uint8_t>((high << 4) | low);
                }
            }
        }

        position = lineEnd < size ? lineEnd + 1u : size;
    }

    if (!found) {
        clearKey(keyDestination, keyCapacity);
        return {NcaHeaderKeyParseError::MissingHeaderKey};
    }
    return {NcaHeaderKeyParseError::None};
}

NcaKeyAreaKeyParseResult NcaKeyAreaKeyParser::parseProdKeys(
    const uint8_t* contents, size_t size,
    uint8_t keyIndex, uint8_t keyGeneration,
    uint8_t* keyDestination, size_t keyCapacity) {
    if (keyDestination != nullptr) secureClear(keyDestination, keyCapacity);
    if (contents == nullptr || keyDestination == nullptr ||
        keyCapacity < kKeyBytes) {
        return {NcaKeyAreaKeyParseError::InvalidInput};
    }
    if (size > kMaximumProdKeysBytes)
        return {NcaKeyAreaKeyParseError::InputTooLarge};
    if (keyIndex >= 3)
        return {NcaKeyAreaKeyParseError::InvalidKeyIndex};
    if (keyGeneration >= kKeyGenerationCount)
        return {NcaKeyAreaKeyParseError::UnsupportedKeyGeneration};

    // Atmosphere maps NCA key-area indices 0/1/2 to application/ocean/system
    // and chooses the maximum of the two NCA key-generation header fields.
    constexpr const char* kKeyAreaTypes[] = {
        "application", "ocean", "system"
    };
    constexpr char kHexDigits[] = "0123456789abcdef";
    char expectedName[40] = {};
    constexpr char kPrefix[] = "key_area_key_";
    std::memcpy(expectedName, kPrefix, sizeof(kPrefix) - 1u);
    size_t nameLength = sizeof(kPrefix) - 1u;
    const char* typeName = kKeyAreaTypes[keyIndex];
    const size_t typeLength = std::strlen(typeName);
    std::memcpy(expectedName + nameLength, typeName, typeLength);
    nameLength += typeLength;
    expectedName[nameLength++] = '_';
    expectedName[nameLength++] = kHexDigits[keyGeneration >> 4u];
    expectedName[nameLength++] = kHexDigits[keyGeneration & 0x0Fu];
    const std::string_view expected(expectedName, nameLength);

    auto equalsAsciiInsensitive = [](std::string_view lhs, std::string_view rhs) {
        if (lhs.size() != rhs.size()) return false;
        for (size_t i = 0; i < lhs.size(); ++i) {
            char a = lhs[i];
            char b = rhs[i];
            if (a >= 'A' && a <= 'Z') a = static_cast<char>(a - 'A' + 'a');
            if (b >= 'A' && b <= 'Z') b = static_cast<char>(b - 'A' + 'a');
            if (a != b) return false;
        }
        return true;
    };

    std::array<uint8_t, kKeyBytes> candidate{};
    bool found = false;
    size_t position = 0;
    while (position < size) {
        size_t lineEnd = position;
        while (lineEnd < size && contents[lineEnd] != '\n') ++lineEnd;
        const auto* rawLine = reinterpret_cast<const char*>(contents + position);
        std::string_view line = trim(std::string_view(rawLine, lineEnd - position));

        if (!line.empty() && line.front() != '#') {
            const size_t equals = line.find('=');
            const std::string_view name = trim(
                equals == std::string_view::npos ? line : line.substr(0, equals));
            if (equalsAsciiInsensitive(name, expected)) {
                if (found) {
                    secureClear(candidate.data(), candidate.size());
                    return {NcaKeyAreaKeyParseError::DuplicateKey};
                }
                found = true;
                if (equals == std::string_view::npos) {
                    secureClear(candidate.data(), candidate.size());
                    return {NcaKeyAreaKeyParseError::InvalidKeyHex};
                }
                const std::string_view value = trim(line.substr(equals + 1u));
                if (value.size() != kKeyBytes * 2u) {
                    secureClear(candidate.data(), candidate.size());
                    return {NcaKeyAreaKeyParseError::InvalidKeyHex};
                }
                for (size_t i = 0; i < kKeyBytes; ++i) {
                    const int high = hexDigit(value[i * 2u]);
                    const int low = hexDigit(value[i * 2u + 1u]);
                    if (high < 0 || low < 0) {
                        secureClear(candidate.data(), candidate.size());
                        return {NcaKeyAreaKeyParseError::InvalidKeyHex};
                    }
                    candidate[i] = static_cast<uint8_t>((high << 4) | low);
                }
            }
        }
        position = lineEnd < size ? lineEnd + 1u : size;
    }

    if (!found) {
        secureClear(candidate.data(), candidate.size());
        return {NcaKeyAreaKeyParseError::MissingKey};
    }
    std::memcpy(keyDestination, candidate.data(), candidate.size());
    secureClear(candidate.data(), candidate.size());
    return {NcaKeyAreaKeyParseError::None};
}

NcaKeyAreaDecryptResult NcaKeyAreaDecryptor::decryptAesCtrKey(
    const uint8_t* encryptedKeyArea, size_t encryptedKeyAreaSize,
    const uint8_t* keyAreaAccessKey, size_t keyAreaAccessKeySize,
    uint8_t* keyDestination, size_t keyCapacity) {
    if (keyDestination != nullptr) secureClear(keyDestination, keyCapacity);
    if (encryptedKeyArea == nullptr || keyAreaAccessKey == nullptr ||
        keyDestination == nullptr) {
        return {NcaKeyAreaDecryptError::InvalidInput};
    }
    if (keyAreaAccessKeySize != NcaKeyAreaKeyParser::kKeyBytes)
        return {NcaKeyAreaDecryptError::InvalidKeySize};
    if (encryptedKeyAreaSize < kEncryptedKeyAreaSize)
        return {NcaKeyAreaDecryptError::EncryptedKeyAreaTooSmall};
    if (keyCapacity < NcaKeyAreaKeyParser::kKeyBytes)
        return {NcaKeyAreaDecryptError::DestinationTooSmall};

    // NcaReader passes encrypted_key_area + DecryptionKey_AesCtr * 16,
    // where DecryptionKey_AesCtr is 2, to GenerateAesKey.
    std::array<uint8_t, NcaKeyAreaKeyParser::kKeyBytes> candidate{};
    Aes128 cipher(keyAreaAccessKey);
    cipher.decryptBlock(
        encryptedKeyArea + kAesCtrKeyOffset, candidate.data());
    std::memcpy(keyDestination, candidate.data(), candidate.size());
    secureClear(candidate.data(), candidate.size());
    return {NcaKeyAreaDecryptError::None};
}

NcaAesCtrDecryptResult NcaAesCtrSectionDecryptor::decryptAtOffset(
    uint8_t* bytes, size_t size,
    const uint8_t* key, size_t keySize,
    uint64_t upperIv, uint64_t absoluteNcaOffset) {
    if ((size != 0 && bytes == nullptr) || key == nullptr)
        return {NcaAesCtrDecryptError::InvalidInput};
    if (keySize != kKeyBytes)
        return {NcaAesCtrDecryptError::InvalidKeySize};
    if (absoluteNcaOffset > static_cast<uint64_t>(std::numeric_limits<int64_t>::max()) ||
        size > static_cast<uint64_t>(INT64_MAX) - absoluteNcaOffset) {
        return {NcaAesCtrDecryptError::OffsetOutOfRange};
    }
    if (size == 0) return {NcaAesCtrDecryptError::None};

    Aes128 cipher(key);
    uint8_t counter[kBlockBytes]{};
    uint8_t streamBlock[kBlockBytes]{};
    for (size_t i = 0; i < 8; ++i) {
        counter[i] = static_cast<uint8_t>(
            upperIv >> ((7u - i) * 8u));
    }
    const uint64_t initialBlock = absoluteNcaOffset / kBlockBytes;
    for (size_t i = 0; i < 8; ++i) {
        counter[8u + i] = static_cast<uint8_t>(
            initialBlock >> ((7u - i) * 8u));
    }

    size_t position = 0;
    size_t streamOffset = static_cast<size_t>(
        absoluteNcaOffset % kBlockBytes);
    while (position < size) {
        cipher.encryptBlock(counter, streamBlock);
        const size_t available = kBlockBytes - streamOffset;
        const size_t count = std::min(available, size - position);
        for (size_t i = 0; i < count; ++i) {
            bytes[position + i] ^= streamBlock[streamOffset + i];
        }
        position += count;
        streamOffset = 0;

        // Atmosphère's CTR storage adds the block number to the entire
        // 128-bit counter in big-endian order.
        for (size_t i = kBlockBytes; i > 0; --i) {
            if (++counter[i - 1u] != 0) break;
        }
    }

    secureClear(counter, sizeof(counter));
    secureClear(streamBlock, sizeof(streamBlock));
    return {NcaAesCtrDecryptError::None};
}

NcaSectionHeaderHashVerificationResult NcaSectionHeaderHashVerifier::verify(
    const uint8_t* decryptedRegion, size_t regionSize,
    const NcaMainHeaderMetadata& metadata) {
    if (decryptedRegion == nullptr)
        return {NcaSectionHeaderHashError::InvalidInput};
    if (regionSize < kRegionSize)
        return {NcaSectionHeaderHashError::HeaderRegionTooSmall};

    size_t verifiedHeaders = 0;
    for (size_t section = 0; section < metadata.fileSystems.size(); ++section) {
        const auto& fsInfo = metadata.fileSystems[section];
        if (fsInfo.startSector == 0 && fsInfo.endSector == 0)
            continue;

        const uint8_t* const sectionHeader =
            decryptedRegion + kFsHeaderOffset + section * kFsHeaderSize;
        const uint8_t* const expectedHash =
            decryptedRegion + kFsHeaderHashOffset + section * kFsHeaderHashSize;

        std::array<uint8_t, kFsHeaderHashSize> actualHash{};
        ams::crypto::Sha256Generator generator{};
        generator.Initialize();
        generator.Update(sectionHeader, kFsHeaderSize);
        generator.GetHash(actualHash.data(), actualHash.size());

        const bool matches = hashesEqual(
            actualHash.data(), expectedHash, actualHash.size());
        secureClear(actualHash.data(), actualHash.size());
        if (!matches) {
            NcaSectionHeaderHashVerificationResult failure{};
            failure.error = NcaSectionHeaderHashError::Mismatch;
            failure.verifiedCount = verifiedHeaders;
            failure.mismatchIndex = static_cast<uint8_t>(section);
            return failure;
        }
        ++verifiedHeaders;
    }

    NcaSectionHeaderHashVerificationResult success{};
    success.verifiedCount = verifiedHeaders;
    return success;
}

NcaHeaderDecryptResult NcaHeaderXtsDecryptor::decryptEncryptedRegion(
    const uint8_t* encrypted, size_t encryptedSize,
    const uint8_t* headerKey, size_t headerKeySize,
    uint64_t ncaEntrySize,
    uint8_t* plaintext, size_t plaintextCapacity,
    NcaMainHeaderMetadata& metadata) {
    if (encrypted == nullptr || headerKey == nullptr || plaintext == nullptr)
        return {NcaHeaderDecryptError::InvalidInput};
    if (headerKeySize != kHeaderKeyBytes)
        return {NcaHeaderDecryptError::InvalidKeySize};
    if (encryptedSize < kEncryptedHeaderRegionSize)
        return {NcaHeaderDecryptError::HeaderRegionTooSmall};
    if (plaintextCapacity < kEncryptedHeaderRegionSize)
        return {NcaHeaderDecryptError::DestinationTooSmall};
    if (ncaEntrySize < kEncryptedHeaderRegionSize)
        return {NcaHeaderDecryptError::EntryTooSmall};

    std::array<uint8_t, kEncryptedHeaderRegionSize> candidate{};
    decryptXtsSector(encrypted, candidate.data(), headerKey, headerKey + 16u, 0);
    decryptXtsSector(encrypted + kSectorSize, candidate.data() + kSectorSize,
                     headerKey, headerKey + 16u, 1);

    const uint8_t* magic = candidate.data() + NcaMainHeaderParser::kMagicOffset;
    const bool nca2 = hasMagic(magic, "NCA2");
    const bool nca3 = hasMagic(magic, "NCA3");
    if (!nca2 && !nca3) {
        secureClear(candidate.data(), candidate.size());
        return {NcaHeaderDecryptError::UnsupportedNcaVersion};
    }

    for (size_t sector = 2; sector < kEncryptedHeaderRegionSize / kSectorSize;
         ++sector) {
        const uint64_t sectorNumber = nca2 ? 0u : static_cast<uint64_t>(sector);
        decryptXtsSector(
            encrypted + sector * kSectorSize,
            candidate.data() + sector * kSectorSize,
            headerKey, headerKey + 16u, sectorNumber);
    }

    NcaMainHeaderMetadata parsedMetadata{};
    const auto parsed = NcaMainHeaderParser::parseDecryptedHeader(
        candidate.data(), NcaMainHeaderParser::kMainHeaderSize,
        ncaEntrySize, parsedMetadata);
    if (!parsed.ok()) {
        secureClear(candidate.data(), candidate.size());
        NcaHeaderDecryptResult failure{};
        failure.error = NcaHeaderDecryptError::InvalidDecryptedHeader;
        failure.parserError = parsed.error;
        return failure;
    }

    // Atmosphere's NcaFsHeaderReader hashes each 0x200-byte section header
    // and compares it with the corresponding fs_header_hash stored in the
    // decrypted NCA main header. The main-header offsets are absolute within
    // the 0xC00-byte decrypted region: FsInfo starts at 0x240 and the four
    // 32-byte section-header hashes start at 0x280.
    // Check every present filesystem-header slot before publishing any
    // plaintext or metadata to the caller.
    const auto hashVerification = NcaSectionHeaderHashVerifier::verify(
        candidate.data(), candidate.size(), parsedMetadata);
    if (!hashVerification.ok()) {
        secureClear(candidate.data(), candidate.size());
        NcaHeaderDecryptResult failure{};
        failure.error = NcaHeaderDecryptError::SectionHeaderHashMismatch;
        failure.sectionHeaderHashMismatchIndex = hashVerification.mismatchIndex;
        failure.sectionHeaderHashesVerified = hashVerification.verifiedCount;
        return failure;
    }

    std::memcpy(plaintext, candidate.data(), candidate.size());
    metadata = parsedMetadata;
    secureClear(candidate.data(), candidate.size());

    NcaHeaderDecryptResult success{};
    success.error = NcaHeaderDecryptError::None;
    success.formatVersion = parsedMetadata.formatVersion;
    success.bytesDecrypted = kEncryptedHeaderRegionSize;
    success.sectionHeaderHashesVerified = hashVerification.verifiedCount;
    return success;
}

} // namespace peanuts::content
