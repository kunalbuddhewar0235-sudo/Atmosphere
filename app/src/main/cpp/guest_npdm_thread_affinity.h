#pragma once

#include <cstddef>
#include <cstdint>
#include <string>

namespace peanuts::runtime {

struct GuestNpdmThreadAffinity {
    uint32_t coreMask = 0;
    int32_t idealCoreId = -1;
    int32_t minimumThreadPriority = -1;
    int32_t maximumThreadPriority = -1;
    int32_t mainThreadPriority = -1;
};

// Opaque proof that an NPDM passed ACID signature verification, structural
// validation, production-policy checks, and ACI0/ACID program-ID authorization.
// Only the authentication functions can populate an instance.
class AuthenticatedGuestNpdmMetadata {
public:
    bool isAuthenticated() const { return authenticated_; }
    const GuestNpdmThreadAffinity& threadAffinity() const { return threadAffinity_; }
    uint64_t programId() const { return programId_; }
    uint32_t signatureKeyGeneration() const { return signatureKeyGeneration_; }

private:
    friend bool authenticateNpdmWithTrustedKeyInternal(
        const uint8_t*, size_t, const uint8_t*, size_t, uint32_t,
        AuthenticatedGuestNpdmMetadata&, std::string*);
#ifdef PEANUTS_NPDM_TESTING
    friend bool authenticateGuestNpdmWithTrustKeyForTesting(
        const uint8_t*, size_t, const uint8_t*, size_t, uint32_t,
        AuthenticatedGuestNpdmMetadata&, std::string*);
#endif
    bool authenticated_ = false;
    GuestNpdmThreadAffinity threadAffinity_{};
    uint64_t programId_ = 0;
    uint32_t signatureKeyGeneration_ = 0;
};

// Bounded structural parser only; it does not establish authenticity.
bool parseGuestNpdmThreadAffinity(const uint8_t* image, size_t imageSize,
                                  GuestNpdmThreadAffinity& result,
                                  std::string* error = nullptr);

// RSA-2048 / RSA-PSS / SHA-256 verification with public exponent 65537.
// ACID signing uses bytes beginning at ACID.modulus with ACID.size bytes.
bool verifyGuestRsa2048PssSha256(const uint8_t* signature, size_t signatureSize,
                                 const uint8_t* modulus, size_t modulusSize,
                                 const uint8_t* message, size_t messageSize);

#ifdef PEANUTS_NPDM_TESTING
// Test-only trust-anchor injection. This declaration is excluded from the
// Android production build so app callers cannot mint trusted metadata using
// arbitrary keys.
bool authenticateGuestNpdmWithTrustKeyForTesting(
    const uint8_t* image, size_t imageSize,
    const uint8_t* trustModulus, size_t trustModulusSize,
    uint32_t expectedKeyGeneration,
    AuthenticatedGuestNpdmMetadata& result,
    std::string* error = nullptr);
#endif

// Retail Switch policy: Atmosphere production ACID roots, key generations 0/1.
// Development signatures are deliberately rejected by this Android launch path.
bool authenticateRetailGuestNpdm(
    const uint8_t* image, size_t imageSize,
    AuthenticatedGuestNpdmMetadata& result,
    std::string* error = nullptr);

} // namespace peanuts::runtime
