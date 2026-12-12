#include "guest_npdm_thread_affinity.h"

#include <boost/multiprecision/cpp_int.hpp>

#include <algorithm>
#include <array>
#include <cstdint>
#include <cstring>
#include <limits>
#include <vector>

namespace peanuts::runtime {
namespace {

using boost::multiprecision::cpp_int;
constexpr size_t kRsa2048Bytes = 256;
constexpr size_t kSha256Bytes = 32;
constexpr size_t kNpdmHeaderBytes = 0x80;
constexpr size_t kAcidHeaderBytes = 0x240;
constexpr uint32_t kMaxRetailKeyGeneration = 1;
constexpr uint8_t kProductionFlag = 1;

constexpr char kRetailRootGeneration0Hex[] = "ddc8ddf24e6df0ca9ec75dc77badfe7d238969b6f206a20288e15591abcb4d502efc9d9476d64cd8ff10fa5e930ab457ac51c71666f41a54c2c5043d1bfe30208aac6f6ff5c7b668b8c9406b42ad1121e78be9750186e4489b0a0af87fe887f28201e6a30fe466ae833f4e9f5e0130a400b99aae5f03cc1860e5ef3b5e1516fe1c8278b52f477c0666885d35a2672010e76c4368d3e45a682a5ae26d73b031531c200944f51a9d22be12a17711e2a1cd409aa28b609befa0d34863a2f8a32c0856522e6019675aa79fdc3f3f692b316ab7884a148480333c9d44b73f4ce175ea37eae81e7c77b7c61aa2f09f1061cd7b5b324c37efb17168530aed517d3522fd";
constexpr char kRetailRootGeneration1Hex[] = "e7aa25c801a5146b01603ed9965abf90aca7fd9b5bbd8a26b0cb20289a7212f52065b3b984581f27bc7ca2c99e1895cfc2732e748c66e59e792bb8070cb04e8eab852142c4c56d889cdb15953f80db7a9a7d4156251718424d8caca57bdb425d5935455d8a02b570c0723546d01d60014acc1c46d3d63552d6e1f83b5deaddb8fe7d50cb3523678bb6e474d260fcfd43bf910881c54f5d169ac49ac6f6f3e1f65c07aa716c13a4b1b366bf904c3da2c40bb83d7a8c19faff6bb91f02ccb6d30c7d191f47f9c74001fa46ea0bd402e03d309a1a0feaa76655f7cb28e2bb99e483c34303eedc1f0223ddd12d39a4657503ef379c06d6faa115f0db1747264f4903";

constexpr uint32_t kSha256RoundConstants[64] = {
    0x428a2f98u,0x71374491u,0xb5c0fbcfu,0xe9b5dba5u,0x3956c25bu,0x59f111f1u,0x923f82a4u,0xab1c5ed5u,
    0xd807aa98u,0x12835b01u,0x243185beu,0x550c7dc3u,0x72be5d74u,0x80deb1feu,0x9bdc06a7u,0xc19bf174u,
    0xe49b69c1u,0xefbe4786u,0x0fc19dc6u,0x240ca1ccu,0x2de92c6fu,0x4a7484aau,0x5cb0a9dcu,0x76f988dau,
    0x983e5152u,0xa831c66du,0xb00327c8u,0xbf597fc7u,0xc6e00bf3u,0xd5a79147u,0x06ca6351u,0x14292967u,
    0x27b70a85u,0x2e1b2138u,0x4d2c6dfcu,0x53380d13u,0x650a7354u,0x766a0abbu,0x81c2c92eu,0x92722c85u,
    0xa2bfe8a1u,0xa81a664bu,0xc24b8b70u,0xc76c51a3u,0xd192e819u,0xd6990624u,0xf40e3585u,0x106aa070u,
    0x19a4c116u,0x1e376c08u,0x2748774cu,0x34b0bcb5u,0x391c0cb3u,0x4ed8aa4au,0x5b9cca4fu,0x682e6ff3u,
    0x748f82eeu,0x78a5636fu,0x84c87814u,0x8cc70208u,0x90befffau,0xa4506cebu,0xbef9a3f7u,0xc67178f2u
};

uint32_t rotateRight(uint32_t value, unsigned shift) {
    return (value >> shift) | (value << (32u - shift));
}

std::array<uint8_t, kSha256Bytes> sha256(const uint8_t* input, size_t inputSize) {
    std::array<uint32_t, 8> state{{
        0x6a09e667u,0xbb67ae85u,0x3c6ef372u,0xa54ff53au,
        0x510e527fu,0x9b05688cu,0x1f83d9abu,0x5be0cd19u
    }};
    const size_t paddedSize = ((inputSize + 9u + 63u) / 64u) * 64u;
    std::vector<uint8_t> padded(paddedSize, 0);
    if (inputSize != 0) std::memcpy(padded.data(), input, inputSize);
    padded[inputSize] = 0x80u;
    const uint64_t bitLength = static_cast<uint64_t>(inputSize) * 8u;
    for (size_t i = 0; i < 8; ++i)
        padded[paddedSize - 1u - i] = static_cast<uint8_t>(bitLength >> (i * 8u));

    for (size_t blockOffset = 0; blockOffset < padded.size(); blockOffset += 64u) {
        uint32_t words[64]{};
        for (size_t i = 0; i < 16; ++i) {
            const size_t p = blockOffset + i * 4u;
            words[i] = (static_cast<uint32_t>(padded[p]) << 24u) |
                       (static_cast<uint32_t>(padded[p + 1u]) << 16u) |
                       (static_cast<uint32_t>(padded[p + 2u]) << 8u) |
                        static_cast<uint32_t>(padded[p + 3u]);
        }
        for (size_t i = 16; i < 64; ++i) {
            const uint32_t s0 = rotateRight(words[i - 15u], 7) ^
                                rotateRight(words[i - 15u], 18) ^
                                (words[i - 15u] >> 3u);
            const uint32_t s1 = rotateRight(words[i - 2u], 17) ^
                                rotateRight(words[i - 2u], 19) ^
                                (words[i - 2u] >> 10u);
            words[i] = words[i - 16u] + s0 + words[i - 7u] + s1;
        }

        uint32_t a = state[0], b = state[1], c = state[2], d = state[3];
        uint32_t e = state[4], f = state[5], g = state[6], h = state[7];
        for (size_t i = 0; i < 64; ++i) {
            const uint32_t sum1 = rotateRight(e, 6) ^ rotateRight(e, 11) ^ rotateRight(e, 25);
            const uint32_t choose = (e & f) ^ ((~e) & g);
            const uint32_t temp1 = h + sum1 + choose + kSha256RoundConstants[i] + words[i];
            const uint32_t sum0 = rotateRight(a, 2) ^ rotateRight(a, 13) ^ rotateRight(a, 22);
            const uint32_t majority = (a & b) ^ (a & c) ^ (b & c);
            const uint32_t temp2 = sum0 + majority;
            h = g; g = f; f = e; e = d + temp1;
            d = c; c = b; b = a; a = temp1 + temp2;
        }
        state[0] += a; state[1] += b; state[2] += c; state[3] += d;
        state[4] += e; state[5] += f; state[6] += g; state[7] += h;
    }

    std::array<uint8_t, kSha256Bytes> digest{};
    for (size_t i = 0; i < state.size(); ++i) {
        digest[i * 4u] = static_cast<uint8_t>(state[i] >> 24u);
        digest[i * 4u + 1u] = static_cast<uint8_t>(state[i] >> 16u);
        digest[i * 4u + 2u] = static_cast<uint8_t>(state[i] >> 8u);
        digest[i * 4u + 3u] = static_cast<uint8_t>(state[i]);
    }
    return digest;
}

cpp_int importBigEndian(const uint8_t* bytes, size_t size) {
    cpp_int value = 0;
    for (size_t i = 0; i < size; ++i) {
        value <<= 8;
        value += bytes[i];
    }
    return value;
}

bool exportBigEndian(uint8_t* output, size_t size, cpp_int value) {
    for (size_t i = size; i > 0; --i) {
        output[i - 1u] = static_cast<uint8_t>((value & 0xff).convert_to<unsigned>());
        value >>= 8;
    }
    return value == 0;
}

std::array<uint8_t, kRsa2048Bytes> decodeRootHex(const char* hex) {
    std::array<uint8_t, kRsa2048Bytes> result{};
    auto nibble = [](char c) -> uint8_t {
        if (c >= '0' && c <= '9') return static_cast<uint8_t>(c - '0');
        if (c >= 'a' && c <= 'f') return static_cast<uint8_t>(c - 'a' + 10);
        if (c >= 'A' && c <= 'F') return static_cast<uint8_t>(c - 'A' + 10);
        return 0;
    };
    for (size_t i = 0; i < result.size(); ++i)
        result[i] = static_cast<uint8_t>((nibble(hex[i * 2u]) << 4u) |
                                         nibble(hex[i * 2u + 1u]));
    return result;
}

uint32_t readU32(const uint8_t* p) {
    return static_cast<uint32_t>(p[0]) |
           (static_cast<uint32_t>(p[1]) << 8u) |
           (static_cast<uint32_t>(p[2]) << 16u) |
           (static_cast<uint32_t>(p[3]) << 24u);
}

uint64_t readU64(const uint8_t* p) {
    uint64_t value = 0;
    for (size_t i = 0; i < 8; ++i)
        value |= static_cast<uint64_t>(p[i]) << (i * 8u);
    return value;
}

void fail(std::string* error, const char* message) {
    if (error) *error = message;
}

} // namespace

bool verifyGuestRsa2048PssSha256(const uint8_t* signature, size_t signatureSize,
                                 const uint8_t* modulus, size_t modulusSize,
                                 const uint8_t* message, size_t messageSize) {
    if (!signature || !modulus || (!message && messageSize != 0) ||
        signatureSize != kRsa2048Bytes || modulusSize != kRsa2048Bytes ||
        messageSize > 0x8000u || modulus[0] == 0 || (modulus[modulusSize - 1u] & 1u) == 0)
        return false;

    try {
        const cpp_int n = importBigEndian(modulus, modulusSize);
        const cpp_int s = importBigEndian(signature, signatureSize);
        constexpr uint32_t exponent = 65537u;
        if (boost::multiprecision::msb(n) != 2047u || s >= n)
            return false;

        const cpp_int encoded = boost::multiprecision::powm(s, exponent, n);
        std::array<uint8_t, kRsa2048Bytes> em{};
        if (!exportBigEndian(em.data(), em.size(), encoded) || em.back() != 0xbcu)
            return false;

        constexpr size_t dbSize = kRsa2048Bytes - kSha256Bytes - 1u;
        std::array<uint8_t, dbSize> database{};
        std::copy_n(em.begin(), dbSize, database.begin());
        const uint8_t* h = em.data() + dbSize;
        const auto messageHash = sha256(message, messageSize);

        std::array<uint8_t, kSha256Bytes + 4u> mgfInput{};
        std::copy(h, h + kSha256Bytes, mgfInput.begin());
        std::array<uint8_t, dbSize> mask{};
        for (uint32_t counter = 0, offset = 0; offset < dbSize; ++counter) {
            const size_t remaining = dbSize - static_cast<size_t>(offset);
            mgfInput[kSha256Bytes] = static_cast<uint8_t>(counter >> 24u);
            mgfInput[kSha256Bytes + 1u] = static_cast<uint8_t>(counter >> 16u);
            mgfInput[kSha256Bytes + 2u] = static_cast<uint8_t>(counter >> 8u);
            mgfInput[kSha256Bytes + 3u] = static_cast<uint8_t>(counter);
            const auto block = sha256(mgfInput.data(), mgfInput.size());
            const size_t take = std::min(remaining, block.size());
            for (size_t i = 0; i < take; ++i)
                mask[static_cast<size_t>(offset) + i] = block[i];
            offset += static_cast<uint32_t>(take);
        }
        for (size_t i = 0; i < dbSize; ++i)
            database[i] ^= mask[i];
        database[0] &= 0x7fu;

        size_t separator = 0;
        while (separator < dbSize && database[separator] == 0)
            ++separator;
        if (separator >= dbSize || database[separator] != 1u ||
            separator + 1u >= dbSize)
            return false;

        const size_t saltOffset = separator + 1u;
        const size_t saltSize = dbSize - saltOffset;
        std::vector<uint8_t> hashInput(8u + messageHash.size() + saltSize, 0);
        std::copy(messageHash.begin(), messageHash.end(), hashInput.begin() + 8);
        std::copy(database.begin() + static_cast<std::ptrdiff_t>(saltOffset),
                  database.end(),
                  hashInput.begin() + static_cast<std::ptrdiff_t>(8u + messageHash.size()));
        const auto calculatedHash = sha256(hashInput.data(), hashInput.size());

        uint8_t difference = 0;
        for (size_t i = 0; i < calculatedHash.size(); ++i)
            difference |= static_cast<uint8_t>(calculatedHash[i] ^ h[i]);
        return difference == 0;
    } catch (...) {
        return false;
    }
}

namespace {

bool authenticateNpdmWithTrustedKeyInternal(
    const uint8_t* image, size_t imageSize,
    const uint8_t* trustModulus, size_t trustModulusSize,
    uint32_t expectedKeyGeneration,
    GuestNpdmThreadAffinity& outputProfile,
    uint64_t& outputProgramId,
    uint32_t& outputKeyGeneration,
    std::string* error) {
    outputProfile = {};
    outputProgramId = 0;
    outputKeyGeneration = 0;
    if (!image || imageSize < kNpdmHeaderBytes || imageSize > 0x8000u ||
        !trustModulus || trustModulusSize != kRsa2048Bytes ||
        expectedKeyGeneration > kMaxRetailKeyGeneration) {
        fail(error, "invalid NPDM or ACID trust-anchor key generation");
        return false;
    }

    // Snapshot untrusted input once so structural parsing, program-ID checks,
    // and signature verification all consume the exact same bytes.
    std::vector<uint8_t> stableImage;
    try {
        stableImage.assign(image, image + imageSize);
    } catch (...) {
        fail(error, "unable to snapshot NPDM metadata");
        return false;
    }
    image = stableImage.data();
    if (readU32(image + 0x04) != expectedKeyGeneration) {
        fail(error, "NPDM signature key generation does not match the trust anchor");
        return false;
    }

    GuestNpdmThreadAffinity profile{};
    if (!parseGuestNpdmThreadAffinity(image, imageSize, profile, error))
        return false;

    const uint32_t aciOffset = readU32(image + 0x70);
    const uint32_t acidOffset = readU32(image + 0x78);
    const uint32_t acidSize = readU32(image + 0x7c);
    if (acidSize < kAcidHeaderBytes) {
        fail(error, "ACID section is smaller than its fixed header");
        return false;
    }
    const uint8_t* acid = image + acidOffset;
    const uint8_t* aci = image + aciOffset;
    const uint32_t signedSize = readU32(acid + 0x204);
    if (signedSize < 0x140u ||
        static_cast<size_t>(signedSize) > static_cast<size_t>(acidSize) - 0x100u) {
        fail(error, "ACID signed-data extent is outside the NPDM section");
        return false;
    }
    const uint64_t signedEnd = uint64_t{0x100} + signedSize;
    const uint64_t acidKacEnd = uint64_t{readU32(acid + 0x230)} +
                                readU32(acid + 0x234);
    if (acidKacEnd > signedEnd) {
        fail(error, "ACID KernelFlags are not covered by the signed-data extent");
        return false;
    }
    const uint32_t acidFlags = readU32(acid + 0x20c);
    if ((acidFlags & kProductionFlag) == 0) {
        fail(error, "non-production ACID metadata is not trusted by retail policy");
        return false;
    }

    const uint64_t programId = readU64(aci + 0x10);
    const uint64_t minimumProgramId = readU64(acid + 0x210);
    const uint64_t maximumProgramId = readU64(acid + 0x218);
    if (minimumProgramId > maximumProgramId ||
        programId < minimumProgramId || programId > maximumProgramId) {
        fail(error, "ACI0 program ID is outside the signed ACID authorization range");
        return false;
    }

    if (!verifyGuestRsa2048PssSha256(
            acid, kRsa2048Bytes, trustModulus, trustModulusSize,
            acid + 0x100, signedSize)) {
        fail(error, "ACID RSA-2048 PSS SHA-256 signature verification failed");
        return false;
    }

    outputProfile = profile;
    outputProgramId = programId;
    outputKeyGeneration = expectedKeyGeneration;
    if (error) error->clear();
    return true;
}

} // namespace

#ifdef PEANUTS_NPDM_TESTING
bool authenticateGuestNpdmWithTrustKeyForTesting(
    const uint8_t* image, size_t imageSize,
    const uint8_t* trustModulus, size_t trustModulusSize,
    uint32_t expectedKeyGeneration,
    AuthenticatedGuestNpdmMetadata& result,
    std::string* error) {
    result = {};
    GuestNpdmThreadAffinity profile{};
    uint64_t programId = 0;
    uint32_t keyGeneration = 0;
    if (!authenticateNpdmWithTrustedKeyInternal(
            image, imageSize, trustModulus, trustModulusSize,
            expectedKeyGeneration, profile, programId, keyGeneration, error))
        return false;
    result.threadAffinity_ = profile;
    result.programId_ = programId;
    result.signatureKeyGeneration_ = keyGeneration;
    result.authenticated_ = true;
    return true;
}
#endif

bool authenticateRetailGuestNpdm(
    const uint8_t* image, size_t imageSize,
    AuthenticatedGuestNpdmMetadata& result,
    std::string* error) {
    result = {};
    if (!image || imageSize < kNpdmHeaderBytes) {
        fail(error, "invalid NPDM image");
        return false;
    }
    const uint32_t keyGeneration = readU32(image + 0x04);
    if (keyGeneration > kMaxRetailKeyGeneration) {
        result = {};
        fail(error, "unsupported retail ACID signature key generation");
        return false;
    }
    static const auto generation0 = decodeRootHex(kRetailRootGeneration0Hex);
    static const auto generation1 = decodeRootHex(kRetailRootGeneration1Hex);
    const auto& key = keyGeneration == 0 ? generation0 : generation1;
    GuestNpdmThreadAffinity profile{};
    uint64_t programId = 0;
    uint32_t verifiedKeyGeneration = 0;
    if (!authenticateNpdmWithTrustedKeyInternal(
            image, imageSize, key.data(), key.size(), keyGeneration,
            profile, programId, verifiedKeyGeneration, error))
        return false;
    result.threadAffinity_ = profile;
    result.programId_ = programId;
    result.signatureKeyGeneration_ = verifiedKeyGeneration;
    result.authenticated_ = true;
    return true;
}

} // namespace peanuts::runtime
