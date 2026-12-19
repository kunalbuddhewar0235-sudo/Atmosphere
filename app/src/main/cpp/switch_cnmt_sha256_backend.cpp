#include <cstddef>
#include <cstdint>

#include <vapours/crypto/crypto_sha256_generator.hpp>

// Shared libvapours SHA-256 primitive for the Rust-owned CNMT and NCA
// verifiers. Keep the implementation in one C++20 translation unit.
extern "C" void peanuts_sha256_compute(
    const std::uint8_t* bytes, std::size_t size, std::uint8_t* output) {
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes, size);
    generator.GetHash(output, 32);
}

// Compatibility symbol retained for older native integrations.
extern "C" void peanuts_cnmt_sha256_compute(
    const std::uint8_t* bytes, std::size_t size, std::uint8_t* output) {
    peanuts_sha256_compute(bytes, size, output);
}
