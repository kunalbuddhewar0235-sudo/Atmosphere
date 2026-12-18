#include "switch_cnmt_digest_verifier.h"

#include <algorithm>
#include <cassert>
#include <cstdint>
#include <vector>

#include <vapours/crypto/crypto_sha256_generator.hpp>

using namespace peanuts::content;

namespace {

void finalizeDigest(std::vector<uint8_t>& bytes) {
    assert(bytes.size() >= CnmtDigestVerifier::kDigestSize);
    const size_t payloadSize = bytes.size() - CnmtDigestVerifier::kDigestSize;
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes.data(), payloadSize);
    generator.GetHash(bytes.data() + payloadSize,
                      CnmtDigestVerifier::kDigestSize);
}

std::vector<uint8_t> fixture(size_t payloadSize = 0x40) {
    std::vector<uint8_t> bytes(
        payloadSize + CnmtDigestVerifier::kDigestSize, 0x5A);
    std::fill(bytes.begin(), bytes.begin() + payloadSize, 0x37);
    finalizeDigest(bytes);
    return bytes;
}

void testVerifiesDigestOverEntirePrecedingCnmt() {
    auto bytes = fixture();
    const auto result = CnmtDigestVerifier::verify(bytes.data(), bytes.size());
    assert(result.ok());
    assert(result.error == CnmtDigestError::None);
    assert(result.hashedBytes == bytes.size() - CnmtDigestVerifier::kDigestSize);
}

void testRejectsModifiedHeaderRecordsOrExtendedData() {
    for (const size_t offset : {size_t{0}, size_t{0x1F}, size_t{0x20}, size_t{0x3F}}) {
        auto bytes = fixture();
        bytes[offset] ^= 0x01;
        const auto result = CnmtDigestVerifier::verify(bytes.data(), bytes.size());
        assert(result.error == CnmtDigestError::DigestMismatch);
    }
}

void testRejectsModifiedTrailingDigest() {
    auto bytes = fixture();
    bytes.back() ^= 0x80;
    const auto result = CnmtDigestVerifier::verify(bytes.data(), bytes.size());
    assert(result.error == CnmtDigestError::DigestMismatch);
}

void testRejectsInvalidAndOutOfRangeInputs() {
    assert(CnmtDigestVerifier::verify(nullptr, 0).error ==
           CnmtDigestError::InvalidInput);

    std::vector<uint8_t> tooSmall(CnmtDigestVerifier::kDigestSize - 1, 0);
    assert(CnmtDigestVerifier::verify(tooSmall.data(), tooSmall.size()).error ==
           CnmtDigestError::FileTooSmall);

    std::vector<uint8_t> tooLarge(CnmtReader::kMaximumFileSize + 1, 0);
    assert(CnmtDigestVerifier::verify(tooLarge.data(), tooLarge.size()).error ==
           CnmtDigestError::FileTooLarge);
}

} // namespace

int main() {
    testVerifiesDigestOverEntirePrecedingCnmt();
    testRejectsModifiedHeaderRecordsOrExtendedData();
    testRejectsModifiedTrailingDigest();
    testRejectsInvalidAndOutOfRangeInputs();
    return 0;
}
