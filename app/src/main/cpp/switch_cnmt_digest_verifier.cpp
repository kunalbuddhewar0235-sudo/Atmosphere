#include "switch_cnmt_digest_verifier.h"
#include "peanuts_cnmt_ffi.h"
#include <vapours/crypto/crypto_sha256_generator.hpp>

namespace peanuts::content {
CnmtDigestResult CnmtDigestVerifier::verify(const uint8_t* bytes,size_t size){
    size_t hashedBytes=0;
    const int32_t status=peanuts_cnmt_digest_verify(bytes,size,&hashedBytes);
    switch(status){
        case 0:return {CnmtDigestError::None,hashedBytes};
        case 1:return {CnmtDigestError::InvalidInput,0};
        case 2:return {CnmtDigestError::FileTooSmall,0};
        case 3:return {CnmtDigestError::FileTooLarge,0};
        case 4:return {CnmtDigestError::DigestMismatch,hashedBytes};
        default:return {CnmtDigestError::InvalidInput,0};
    }
}
} // namespace peanuts::content

// Temporary narrow backend: Rust owns validation, digest placement,
// constant-time comparison and error mapping; C++ only computes SHA-256.
extern "C" void peanuts_cnmt_sha256_compute(
    const uint8_t* bytes,size_t size,uint8_t* output){
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes,size);
    generator.GetHash(output,32);
}
