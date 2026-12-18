#include "switch_cnmt_digest_verifier.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <vector>

#include <vapours/crypto/crypto_sha256_generator.hpp>

using namespace peanuts::content;

namespace {
void appendDigest(std::vector<uint8_t>& bytes) {
    std::array<uint8_t, 32> digest{};
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes.data(), bytes.size());
    generator.GetHash(digest.data(), digest.size());
    bytes.insert(bytes.end(), digest.begin(), digest.end());
}
void testValidDigest() {
    std::vector<uint8_t> cnmt(0x20 + 0x38 + 0x10 + 19, 0x5A);
    appendDigest(cnmt);
    assert(CnmtTrailingDigestVerifier::verify(cnmt.data(), cnmt.size()).ok());
}
void testDetectsBodyAndDigestCorruption() {
    std::vector<uint8_t> cnmt(0x20 + 0x20, 0xA5);
    appendDigest(cnmt);
    cnmt[3] ^= 1;
    assert(CnmtTrailingDigestVerifier::verify(cnmt.data(), cnmt.size()).error ==
           CnmtDigestError::DigestMismatch);
    cnmt[3] ^= 1;
    cnmt.back() ^= 0x80;
    assert(CnmtTrailingDigestVerifier::verify(cnmt.data(), cnmt.size()).error ==
           CnmtDigestError::DigestMismatch);
}
void testRejectsInvalidAndTruncatedInput() {
    assert(CnmtTrailingDigestVerifier::verify(nullptr, 64).error ==
           CnmtDigestError::InvalidInput);
    std::array<uint8_t, 63> shortCnmt{};
    assert(CnmtTrailingDigestVerifier::verify(shortCnmt.data(), shortCnmt.size()).error ==
           CnmtDigestError::TooSmall);
}
}
int main() {
    testValidDigest();
    testDetectsBodyAndDigestCorruption();
    testRejectsInvalidAndTruncatedInput();
    return 0;
}
