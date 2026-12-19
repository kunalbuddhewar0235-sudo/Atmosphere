#include <cstddef>
#include <cstdint>

#include <vapours/crypto/crypto_sha256_generator.hpp>

// Narrow libvapours adapter used by the Rust-owned CNMT digest verifier.
// Keep this in its own translation unit so every host executable that links
// the Rust static archive can satisfy the symbol, even if it does not call
// the CNMT verifier itself.
extern "C" void peanuts_cnmt_sha256_compute(
    const std::uint8_t* bytes, std::size_t size, std::uint8_t* output) {
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes, size);
    generator.GetHash(output, 32);
}
