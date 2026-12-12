#include "guest_npdm_thread_affinity.h"
#include "guest_npdm_test_fixture.h"

#include <array>
#include <cassert>
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace {

using peanuts::runtime::AuthenticatedGuestNpdmMetadata;

void testRetailAciSignatureVerificationWithInjectedTestAnchor() {
    using peanuts::runtime::AuthenticatedGuestNpdmMetadata;
    auto npdm = peanuts::test::makeSignedNpdm();
    const auto modulus = peanuts::test::testTrustModulus();
    constexpr size_t acidOffset = 0x80;
    constexpr size_t signedOffset = acidOffset + 0x100;
    constexpr size_t signedSize = 0x144;

    assert(peanuts::runtime::verifyGuestRsa2048PssSha256(
        npdm.data() + acidOffset, 256, modulus.data(), modulus.size(),
        npdm.data() + signedOffset, signedSize));

    AuthenticatedGuestNpdmMetadata authenticated{};
    std::string error;
    assert(peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(error.empty());
    assert(authenticated.isAuthenticated());
    assert(authenticated.signatureKeyGeneration() == 0);
    assert(authenticated.programId() == 0x0100000000001234ull);
    const auto& profile = authenticated.threadAffinity();
    assert(profile.coreMask == 0b0110u);
    assert(profile.idealCoreId == 2);
    assert(profile.minimumThreadPriority == 10);
    assert(profile.maximumThreadPriority == 30);
    assert(profile.mainThreadPriority == 20);

    // A test trust anchor is not the embedded retail Switch trust anchor.
    // Failure must also clear a previously successful authentication result.
    assert(!peanuts::runtime::authenticateRetailGuestNpdm(
        npdm.data(), npdm.size(), authenticated, &error));
    assert(!authenticated.isAuthenticated());
}

void testTamperedSignatureAndSignedDataAreRejected() {
    const auto modulus = peanuts::test::testTrustModulus();
    auto npdm = peanuts::test::makeSignedNpdm();
    AuthenticatedGuestNpdmMetadata authenticated{};
    std::string error;

    assert(peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(authenticated.isAuthenticated());

    // Reusing an output object must not preserve a stale authentication grant.
    npdm[0x80 + 7] ^= 0x80u;
    assert(!peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(!authenticated.isAuthenticated());
    assert(!error.empty());

    npdm = peanuts::test::makeSignedNpdm();
    npdm[0x80 + 0x110] ^= 0x01u; // signed ACID modulus byte
    assert(!peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(!authenticated.isAuthenticated());
}

void testUnsignedAciAuthorizationAndKeyGenerationAreRejected() {
    const auto modulus = peanuts::test::testTrustModulus();
    auto npdm = peanuts::test::makeSignedNpdm();
    AuthenticatedGuestNpdmMetadata authenticated{};
    std::string error;

    // ACI0 is outside the ACID signature itself, so it must be checked
    // independently against the signed ACID program-ID interval.
    peanuts::test::put64(npdm, 0x80 + 0x244 + 0x10,
                        0x0100000000003000ull);
    assert(!peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(!authenticated.isAuthenticated());
    assert(error.find("program ID") != std::string::npos);

    npdm = peanuts::test::makeSignedNpdm();
    peanuts::test::put32(npdm, 0x04, 1);
    assert(!peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(!authenticated.isAuthenticated());
    assert(error.find("key generation") != std::string::npos);
}

void testProductionAndSectionBoundsAreRequired() {
    const auto modulus = peanuts::test::testTrustModulus();
    auto npdm = peanuts::test::makeSignedNpdm();
    AuthenticatedGuestNpdmMetadata authenticated{};
    std::string error;

    // The retail trust API must reject dev/non-production ACID metadata.
    peanuts::test::put32(npdm, 0x80 + 0x20C, 0);
    assert(!peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(!authenticated.isAuthenticated());
    assert(error.find("production") != std::string::npos);

    npdm = peanuts::test::makeSignedNpdm();
    peanuts::test::put32(npdm, 0x80 + 0x204, 0x1000);
    assert(!peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(!authenticated.isAuthenticated());
    assert(error.find("extent") != std::string::npos);

    npdm = peanuts::test::makeSignedNpdm();
    peanuts::test::put32(npdm, 0x70, 0xfffffff0u);
    assert(!peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(!authenticated.isAuthenticated());

    // Relocate ACID KernelFlags after the signed extent while keeping the
    // outer ACID section structurally valid. It must not authorize a profile.
    npdm = peanuts::test::makeSignedNpdm();
    constexpr size_t oldAciOffset = 0x80 + 0x244;
    npdm.insert(npdm.begin() + static_cast<std::ptrdiff_t>(oldAciOffset), 4, 0);
    peanuts::test::put32(npdm, 0x70, static_cast<uint32_t>(oldAciOffset + 4));
    peanuts::test::put32(npdm, 0x7C, 0x248);
    peanuts::test::put32(npdm, 0x80 + 0x230, 0x244);
    peanuts::test::put32(npdm, 0x80 + 0x244,
                         peanuts::test::kernelFlags(4, 63, 0, 3));
    assert(!peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), modulus.data(), modulus.size(), 0,
        authenticated, &error));
    assert(!authenticated.isAuthenticated());
    assert(error.find("not covered") != std::string::npos);
}

void testInvalidTrustAnchorsAreRejected() {
    auto npdm = peanuts::test::makeSignedNpdm();
    const auto modulus = peanuts::test::testTrustModulus();
    std::array<uint8_t, 255> truncatedKey{};
    AuthenticatedGuestNpdmMetadata authenticated{};
    std::string error;
    assert(!peanuts::runtime::authenticateGuestNpdmWithTrustKeyForTesting(
        npdm.data(), npdm.size(), truncatedKey.data(), truncatedKey.size(), 0,
        authenticated, &error));
    assert(!authenticated.isAuthenticated());

    std::array<uint8_t, 256> allZeroKey{};
    assert(!peanuts::runtime::verifyGuestRsa2048PssSha256(
        npdm.data() + 0x80, 256, allZeroKey.data(), allZeroKey.size(),
        npdm.data() + 0x180, 0x144));
    (void)modulus;
}

} // namespace

int main() {
    testRetailAciSignatureVerificationWithInjectedTestAnchor();
    testTamperedSignatureAndSignedDataAreRejected();
    testUnsignedAciAuthorizationAndKeyGenerationAreRejected();
    testProductionAndSectionBoundsAreRequired();
    testInvalidTrustAnchorsAreRejected();
}
