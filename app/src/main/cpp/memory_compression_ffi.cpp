#include <climits>
#include <cstddef>
#include <cstdint>

#include "lz4.h"

#define ZSTD_STATIC_LINKING_ONLY
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-function"
#define ZSTDLIB_VISIBLE static
#define ZSTDLIB_HIDDEN static
#include "zstd.h"
#include "zstd.inc"
#pragma GCC diagnostic pop

extern "C" {

std::size_t peanuts_lz4_compress_bound(std::size_t source_size) noexcept {
    if (source_size > static_cast<std::size_t>(INT_MAX)) return 0;
    const int bound = LZ4_compressBound(static_cast<int>(source_size));
    return bound > 0 ? static_cast<std::size_t>(bound) : 0;
}

std::int32_t peanuts_lz4_compress(
    const std::uint8_t* source,
    std::size_t source_size,
    std::uint8_t* destination,
    std::size_t destination_capacity) noexcept {
    if (!source || !destination || source_size > static_cast<std::size_t>(INT_MAX)
        || destination_capacity > static_cast<std::size_t>(INT_MAX)) return -1;
    return LZ4_compress_default(
        reinterpret_cast<const char*>(source),
        reinterpret_cast<char*>(destination),
        static_cast<int>(source_size),
        static_cast<int>(destination_capacity));
}

std::int32_t peanuts_lz4_decompress(
    const std::uint8_t* source,
    std::size_t source_size,
    std::uint8_t* destination,
    std::size_t destination_capacity) noexcept {
    if (!source || !destination || source_size > static_cast<std::size_t>(INT_MAX)
        || destination_capacity > static_cast<std::size_t>(INT_MAX)) return -1;
    return LZ4_decompress_safe(
        reinterpret_cast<const char*>(source),
        reinterpret_cast<char*>(destination),
        static_cast<int>(source_size),
        static_cast<int>(destination_capacity));
}

std::size_t peanuts_zstd_compress_bound(std::size_t source_size) noexcept {
    const std::size_t bound = ZSTD_compressBound(source_size);
    return ZSTD_isError(bound) ? 0 : bound;
}

std::size_t peanuts_zstd_compress(
    const std::uint8_t* source,
    std::size_t source_size,
    std::uint8_t* destination,
    std::size_t destination_capacity,
    std::int32_t compression_level) noexcept {
    if (!source || !destination || source_size > static_cast<std::size_t>(INT_MAX)
        || destination_capacity > static_cast<std::size_t>(INT_MAX)) return 0;
    const std::size_t written = ZSTD_compress(
        destination, destination_capacity, source, source_size,
        compression_level > 0 ? compression_level : 3);
    return ZSTD_isError(written) ? 0 : written;
}

std::size_t peanuts_zstd_decompress(
    const std::uint8_t* source,
    std::size_t source_size,
    std::uint8_t* destination,
    std::size_t destination_capacity) noexcept {
    if (!source || !destination || source_size > static_cast<std::size_t>(INT_MAX)
        || destination_capacity > static_cast<std::size_t>(INT_MAX)) return 0;
    const std::size_t written = ZSTD_decompress(
        destination, destination_capacity, source, source_size);
    return ZSTD_isError(written) ? 0 : written;
}

std::uint32_t peanuts_memory_compression_abi_version() noexcept {
    return 1;
}

} // extern "C"
